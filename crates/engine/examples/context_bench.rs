//! Manual large-context benchmark comparing the SQLite blackboard with a
//! structured-file blackboard that materializes the full JSON document.
//! Run with `cargo run --release -p hl-engine --example context_bench -- <mode>`.

use hl_core::{
    ContextScope, HandoffRecord, OrchestrationRunId, OwnershipRecord, VerificationStatus, WorkerId,
    WorkerLabel,
};
use hl_engine::context::ContextStore;
use rusqlite::params;
use serde::Deserialize;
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
    let globs_per_owner = env_usize("CONTEXT_BENCH_GLOBS_PER_OWNER", 128);
    let brief_len = env_usize("CONTEXT_BENCH_BRIEF_LEN", 134_217_728);
    let result = match mode.as_str() {
        "seed" => seed(&root, entries, value_len),
        "seed-handoffs" => seed_handoffs(&root, handoffs, handoff_len),
        "seed-ownership" => seed_ownership(&root, ownership, ownership_len),
        "seed-brief" => seed_brief(&root, brief_len),
        "seed-edit-overlaps" => seed_edit_overlaps(&root, ownership, ownership_len),
        "seed-selective-overlaps" => {
            seed_selective_overlaps(&root, ownership, globs_per_owner, ownership_len)
        }
        "seed-batch-ownership" => seed_batch_ownership(&root, ownership, ownership_len),
        "sqlite-write" => sqlite_write(&root, entries, value_len),
        "sqlite-write-batch" => sqlite_write_batch(&root, entries, value_len),
        "sqlite-lookup" => sqlite_lookup(&root, entries, lookups),
        "borrowed-entry-lookup" => borrowed_entry_lookup(&root, entries, lookups),
        "chunked-entry-lookup" => chunked_entry_lookup(&root, entries, lookups),
        "naive-lookup" => naive_lookup(&root, entries, lookups),
        "sqlite-scan" => sqlite_scan(&root),
        "naive-scan" => naive_scan(&root),
        "sqlite-preamble" => sqlite_preamble(&root),
        "naive-preamble" => naive_preamble(&root),
        "sqlite-handoff-preamble" => sqlite_handoff_preamble(&root),
        "full-handoff-preamble" => full_handoff_preamble(&root),
        "sqlite-brief-preamble" => sqlite_brief_preamble(&root),
        "full-brief-preamble" => full_brief_preamble(&root),
        "collect-brief-scan" => collect_brief_scan(&root),
        "chunked-brief-scan" => chunked_brief_scan(&root),
        "merge-brief-full" => merge_brief_full(&root),
        "merge-brief-compact" => merge_brief_compact(&root),
        "preview-handoff-list" => preview_handoff_list(&root),
        "sqlite-ownership-preamble" => sqlite_ownership_preamble(&root),
        "collect-ownership-preamble" => collect_ownership_preamble(&root),
        "indexed-edit-overlaps" => indexed_edit_overlaps(&root),
        "indexed-selective-edit-overlaps" => indexed_selective_edit_overlaps(&root),
        "batch-edit-overlaps" => batch_edit_overlaps(&root, lookups, ownership_len),
        "json-selective-edit-overlaps" => json_selective_edit_overlaps(&root),
        "legacy-selective-edit-overlaps" => legacy_selective_edit_overlaps(&root),
        "collect-edit-overlaps" => collect_edit_overlaps(&root),
        "collect-large-edit-overlaps" => collect_large_edit_overlaps(&root, ownership_len),
        "stream-large-edit-overlaps" => stream_large_edit_overlaps(&root, ownership_len),
        "unrooted-absolute-edit-overlaps" => unrooted_absolute_edit_overlaps(&root),
        "rooted-absolute-edit-overlaps" => rooted_absolute_edit_overlaps(&root),
        "indexed-ownership-overlaps" => indexed_ownership_overlaps(&root),
        "batch-ownership-overlaps" => batch_ownership_overlaps(&root, lookups),
        "unbatched-ownership-overlaps" => unbatched_ownership_overlaps(&root, lookups),
        "collect-large-ownership-overlaps" => {
            collect_large_ownership_overlaps(&root, ownership_len)
        }
        "stream-large-ownership-overlaps" => stream_large_ownership_overlaps(&root, ownership_len),
        "collect-claim-overlaps" => collect_claim_overlaps(&root, ownership_len),
        "stream-claim-overlaps" => stream_claim_overlaps(&root, ownership_len),
        "collect-handoff-overlaps" => collect_handoff_overlaps(&root, ownership_len),
        "stream-handoff-overlaps" => stream_handoff_overlaps(&root, ownership_len),
        "collect-ownership-overlaps" => collect_ownership_overlaps(&root),
        "stream-ownership-scan" => stream_ownership_scan(&root),
        "stream-ownership-parts" => stream_ownership_parts(&root),
        "collect-ownership-scan" => collect_ownership_scan(&root),
        "stream-handoff-scan" => stream_handoff_scan(&root),
        "chunked-handoff-scan" => chunked_handoff_scan(&root),
        "collect-handoff-scan" => collect_handoff_scan(&root),
        "preview-entry-list" => preview_entry_list(&root),
        "collect-entry-list" => collect_entry_list(&root),
        "borrowed-entry-list" => borrowed_entry_list(&root),
        "chunked-entry-list" => chunked_entry_list(&root),
        "sqlite-list" => sqlite_list(&root),
        "naive-list" => naive_list(&root),
        _ => {
            eprintln!(
                "usage: context_bench seed|seed-handoffs|seed-ownership|seed-brief|seed-edit-overlaps|seed-selective-overlaps|sqlite-write|sqlite-write-batch|sqlite-lookup|borrowed-entry-lookup|chunked-entry-lookup|naive-lookup|sqlite-preamble|naive-preamble|sqlite-handoff-preamble|full-handoff-preamble|preview-handoff-list|sqlite-brief-preamble|full-brief-preamble|collect-brief-scan|chunked-brief-scan|merge-brief-full|merge-brief-compact|sqlite-ownership-preamble|collect-ownership-preamble|indexed-edit-overlaps|indexed-selective-edit-overlaps|batch-edit-overlaps|json-selective-edit-overlaps|collect-edit-overlaps|collect-large-edit-overlaps|stream-large-edit-overlaps|unrooted-absolute-edit-overlaps|rooted-absolute-edit-overlaps|indexed-ownership-overlaps|collect-ownership-overlaps|collect-large-ownership-overlaps|stream-large-ownership-overlaps|collect-claim-overlaps|stream-claim-overlaps|collect-handoff-overlaps|stream-handoff-overlaps|stream-ownership-scan|stream-ownership-parts|collect-ownership-scan|stream-handoff-scan|chunked-handoff-scan|collect-handoff-scan|preview-entry-list|collect-entry-list|borrowed-entry-list|chunked-entry-list|sqlite-scan|naive-scan|sqlite-list|naive-list [dir]"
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

fn value(len: usize) -> String {
    "x".repeat(len)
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
                "INSERT INTO entries(scope, key, value, value_preview, author_worker, version, updated_at)
                 VALUES (?1, ?2, ?3, substr(?3, 1, 160), '00000000-0000-0000-0000-0000000000aa', 1, 0)",
            )
            .map_err(|error| error.to_string())?;
        let scope = scope().storage_key();
        let value = value(value_len);
        for index in 0..entries {
            insert
                .execute(params![scope, key(index), value])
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
    if summary_len > 65_536 {
        let mut store =
            ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
        let summary = format!("worker handoff start {}", "x".repeat(summary_len));
        for index in 0..handoffs {
            let worker_index = index + 1;
            let worker = WorkerId(
                format!("00000000-0000-0000-0000-{worker_index:012x}")
                    .parse()
                    .map_err(|error: uuid::Error| error.to_string())?,
            );
            let label = WorkerLabel::new(format!("worker-{index:08}"));
            let handoff = HandoffRecord {
                worker,
                summary: summary.clone().into(),
                changed_files: Vec::new(),
                branch: None,
                verification_status: VerificationStatus::Ok,
                open_questions: Vec::new(),
                updated_at: chrono::Utc::now(),
            };
            store
                .record_handoff(scope(), &handoff, &label)
                .map_err(|error| error.to_string())?;
        }
        return Ok(format!(
            "seeded handoffs={handoffs} summary_len={summary_len} elapsed_ms={:.3}",
            started.elapsed().as_secs_f64() * 1000.0
        ));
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
                "INSERT INTO handoffs(
                    scope, worker, worker_label, summary, summary_preview, changed_files_json, branch,
                    verification_status, open_questions_json, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, substr(?4, 1, 160), '[]', NULL, 'ok', '[]', ?5)
                 ON CONFLICT(scope, worker) DO UPDATE SET
                    summary = excluded.summary,
                    summary_preview = excluded.summary_preview,
                    updated_at = excluded.updated_at",
            )
            .map_err(|error| error.to_string())?;
        let scope = scope().storage_key();
        let summary = format!("worker handoff start {}", "x".repeat(summary_len));
        for index in 0..handoffs {
            insert
                .execute(params![
                    scope,
                    format!("00000000-0000-0000-0000-{index:012x}"),
                    format!("worker-{index:08}"),
                    summary,
                    index as i64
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
                    owned_globs_preview, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, ?7)
                 ON CONFLICT(scope, worker) DO UPDATE SET
                    worker_label = excluded.worker_label,
                    worktree_path = excluded.worktree_path,
                    owned_globs_json = excluded.owned_globs_json,
                    owned_globs_preview = excluded.owned_globs_preview,
                    updated_at = excluded.updated_at",
            )
            .map_err(|error| error.to_string())?;
        let mut insert_index = transaction
            .prepare(
                "INSERT INTO ownership_glob_index(
                    scope, root_component, worker, glob_index, literal_prefix, required_literal
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )
            .map_err(|error| error.to_string())?;
        let mut insert_value = transaction
            .prepare(
                "INSERT INTO ownership_glob_values(scope, worker, glob_index, owned_glob)
                 VALUES (?1, ?2, ?3, ?4)",
            )
            .map_err(|error| error.to_string())?;
        let scope = scope().storage_key();
        let glob = "x".repeat(glob_len);
        let padding_prefix: String = glob.chars().take(256).collect();
        for index in 0..workers {
            let worker = format!("00000000-0000-0000-0000-{index:012x}");
            let label = format!("worker-{index:08}");
            let root_glob = format!("root-{index:04}/**");
            let root_prefix = format!("root-{index:04}");
            let globs_json = format!("[\"{root_glob}\",\"{glob}\"]");
            let globs_preview = format!("{root_glob}, {glob}")
                .chars()
                .take(160)
                .collect::<String>();
            insert
                .execute(params![
                    scope,
                    worker,
                    label,
                    format!("/tmp/worktree-{index:08}"),
                    globs_json,
                    globs_preview,
                    index as i64
                ])
                .map_err(|error| error.to_string())?;
            insert_index
                .execute(params![
                    scope,
                    root_prefix,
                    worker,
                    0_i64,
                    root_prefix,
                    bench_required_literal(&root_glob)
                ])
                .map_err(|error| error.to_string())?;
            insert_index
                .execute(params![
                    scope,
                    padding_prefix,
                    worker,
                    1_i64,
                    padding_prefix,
                    bench_required_literal(&glob)
                ])
                .map_err(|error| error.to_string())?;
            insert_value
                .execute(params![scope, worker, 1_i64, glob])
                .map_err(|error| error.to_string())?;
        }
    }
    transaction.commit().map_err(|error| error.to_string())?;
    Ok(format!(
        "seeded ownership={workers} glob_len={glob_len} elapsed_ms={:.3}",
        started.elapsed().as_secs_f64() * 1000.0
    ))
}

fn seed_brief(root: &Path, brief_len: usize) -> Result<String, String> {
    let started = Instant::now();
    fs::create_dir_all(root.join("sqlite")).map_err(|error| error.to_string())?;
    if brief_len > 65_536 {
        let mut store =
            ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
        store
            .set_brief(
                scope(),
                "bench goal",
                &["x".repeat(brief_len)],
                &["cargo test".to_owned()],
            )
            .map_err(|error| error.to_string())?;
        return Ok(format!(
            "seeded brief_len={brief_len} elapsed_ms={:.3}",
            started.elapsed().as_secs_f64() * 1000.0
        ));
    }
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    drop(store);
    let connection =
        rusqlite::Connection::open(sqlite_db(root)).map_err(|error| error.to_string())?;
    let huge_constraint = "x".repeat(brief_len);
    let item_preview = "x".repeat(16_385.min(brief_len));
    let mut preamble_preview = format!(
        "Goal: bench goal\nConstraints:\n- {huge_constraint}\nVerification commands:\n- cargo test\n"
    );
    preamble_preview.truncate(16384);
    let transaction = connection
        .unchecked_transaction()
        .map_err(|error| error.to_string())?;
    transaction
        .execute(
            "INSERT INTO briefs(scope, goal, preamble_preview, updated_at)
             VALUES (?1, 'bench goal', ?2, 0)
             ON CONFLICT(scope) DO UPDATE SET
                goal = excluded.goal,
                preamble_preview = excluded.preamble_preview,
                updated_at = excluded.updated_at",
            params![scope().storage_key(), preamble_preview],
        )
        .map_err(|error| error.to_string())?;
    for table in ["brief_items", "brief_item_previews"] {
        transaction
            .execute(
                &format!("DELETE FROM {table} WHERE scope = ?1"),
                params![scope().storage_key()],
            )
            .map_err(|error| error.to_string())?;
    }
    transaction
        .execute(
            "INSERT INTO brief_items(scope, kind, item_index, value)
             VALUES (?1, 'constraint', 0, ?2)",
            params![scope().storage_key(), huge_constraint],
        )
        .map_err(|error| error.to_string())?;
    transaction
        .execute(
            "INSERT INTO brief_item_previews(scope, kind, item_index, value_preview)
             VALUES (?1, 'constraint', 0, ?2)",
            params![scope().storage_key(), item_preview],
        )
        .map_err(|error| error.to_string())?;
    transaction
        .execute(
            "INSERT INTO brief_items(scope, kind, item_index, value)
             VALUES (?1, 'verification', 0, 'cargo test')",
            params![scope().storage_key()],
        )
        .map_err(|error| error.to_string())?;
    transaction
        .execute(
            "INSERT INTO brief_item_previews(scope, kind, item_index, value_preview)
             VALUES (?1, 'verification', 0, 'cargo test')",
            params![scope().storage_key()],
        )
        .map_err(|error| error.to_string())?;
    transaction.commit().map_err(|error| error.to_string())?;
    Ok(format!(
        "seeded brief_len={brief_len} elapsed_ms={:.3}",
        started.elapsed().as_secs_f64() * 1000.0
    ))
}

fn collect_brief_scan(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let brief = store
        .brief(scope())
        .map_err(|error| error.to_string())?
        .ok_or("missing bench brief")?;
    let bytes = brief.goal.len()
        + brief
            .constraints
            .iter()
            .map(|value| value.len())
            .sum::<usize>()
        + brief
            .verification_commands
            .iter()
            .map(|value| value.len())
            .sum::<usize>();
    let elapsed = started.elapsed();
    Ok(format!(
        "collect_brief_scan bytes={bytes} elapsed_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0
    ))
}

fn chunked_brief_scan(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let bytes = store
        .fold_brief_chunk_streams(
            scope(),
            0usize,
            |bytes, _updated_at| bytes,
            |bytes, _kind, _index| bytes,
            |bytes, chunk| bytes + chunk.len(),
        )
        .map_err(|error| error.to_string())?
        .ok_or("missing bench brief")?;
    let elapsed = started.elapsed();
    Ok(format!(
        "chunked_brief_scan bytes={bytes} elapsed_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0
    ))
}

fn merge_brief_full(root: &Path) -> Result<String, String> {
    let mut store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let brief = store
        .merge_brief(scope(), "bench goal updated", None, None)
        .map_err(|error| error.to_string())?;
    let elapsed = started.elapsed().as_secs_f64() * 1000.0;
    let bytes = brief
        .constraints
        .iter()
        .chain(brief.verification_commands.iter())
        .map(|value| value.len())
        .sum::<usize>();
    Ok(format!(
        "merge_brief_full goal_len={} bytes={bytes} elapsed_ms={elapsed:.3}",
        brief.goal.len()
    ))
}

fn merge_brief_compact(root: &Path) -> Result<String, String> {
    let mut store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    store
        .merge_brief_compact(scope(), "bench goal updated", None, None)
        .map_err(|error| error.to_string())?;
    let elapsed = started.elapsed().as_secs_f64() * 1000.0;
    let preamble = store
        .render_preamble(scope(), 16_384)
        .map_err(|error| error.to_string())?;
    Ok(format!(
        "merge_brief_compact preamble_len={} elapsed_ms={elapsed:.3}",
        preamble.len()
    ))
}

fn bench_required_literal(glob: &str) -> String {
    glob.split(|character| ['*', '?', '/', '[', ']', '{', '}', '\\'].contains(&character))
        .max_by_key(|part| part.len())
        .unwrap_or("")
        .chars()
        .take(128)
        .collect()
}

fn selective_glob(worker: usize, index: usize, glob_len: usize) -> String {
    let token = format!("w{worker:04}-i{index:04}");
    let padding = glob_len.saturating_sub(token.len() + 16);
    format!("src/*{token}{}/**", "x".repeat(padding))
}

fn selective_target(glob_len: usize) -> PathBuf {
    let glob = selective_glob(0, 0, glob_len);
    let segment = glob.trim_start_matches("src/*").trim_end_matches("/**");
    PathBuf::from(format!("src/target-{segment}/lib.rs"))
}

fn seed_selective_overlaps(
    root: &Path,
    workers: usize,
    globs_per_owner: usize,
    glob_len: usize,
) -> Result<String, String> {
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
                    owned_globs_preview, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, ?7)",
            )
            .map_err(|error| error.to_string())?;
        let mut insert_index = transaction
            .prepare(
                "INSERT INTO ownership_glob_index(
                    scope, root_component, worker, glob_index, literal_prefix, required_literal
                 ) VALUES (?1, 'src', ?2, ?3, 'src', ?4)",
            )
            .map_err(|error| error.to_string())?;
        let mut insert_value = transaction
            .prepare(
                "INSERT INTO ownership_glob_values(scope, worker, glob_index, owned_glob)
                 VALUES (?1, ?2, ?3, ?4)",
            )
            .map_err(|error| error.to_string())?;
        let scope = scope().storage_key();
        for worker_index in 0..workers {
            let worker = format!("00000000-0000-0000-0000-{worker_index:012x}");
            let worktree = format!("/tmp/worktree-{worker_index:08}");
            let globs = (0..globs_per_owner)
                .map(|index| selective_glob(worker_index, index, glob_len))
                .collect::<Vec<_>>();
            let globs_json = serde_json::to_string(&globs).map_err(|error| error.to_string())?;
            let globs_preview = globs.join(", ").chars().take(160).collect::<String>();
            insert
                .execute(params![
                    scope,
                    worker,
                    format!("worker-{worker_index:08}"),
                    worktree,
                    globs_json,
                    globs_preview,
                    worker_index as i64
                ])
                .map_err(|error| error.to_string())?;
            for (index, glob) in globs.iter().enumerate() {
                insert_index
                    .execute(params![
                        scope,
                        worker,
                        index as i64,
                        bench_required_literal(glob)
                    ])
                    .map_err(|error| error.to_string())?;
                insert_value
                    .execute(params![scope, worker, index as i64, glob])
                    .map_err(|error| error.to_string())?;
            }
        }
    }
    transaction.commit().map_err(|error| error.to_string())?;
    Ok(format!(
        "seeded selective_overlaps={workers} globs_per_owner={globs_per_owner} glob_len={glob_len} elapsed_ms={:.3}",
        started.elapsed().as_secs_f64() * 1000.0
    ))
}

fn indexed_selective_edit_overlaps(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let target = selective_target(env_usize("CONTEXT_BENCH_OWNERSHIP_LEN", 147_456));
    let started = Instant::now();
    let (rows, bytes) = store
        .fold_ownership_edit_overlaps(
            scope(),
            &[target],
            None,
            (0usize, 0usize),
            |(rows, bytes), overlap| (rows + 1, bytes + overlap.owned_glob.len()),
        )
        .map_err(|error| error.to_string())?;
    Ok(format!(
        "indexed_selective_edit_overlaps rows={rows} bytes={bytes} elapsed_ms={:.3}",
        started.elapsed().as_secs_f64() * 1000.0
    ))
}

fn batch_edit_overlaps(root: &Path, file_count: usize, glob_len: usize) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let padding = glob_len.saturating_sub(32);
    let files = (0..file_count)
        .map(|index| {
            PathBuf::from(format!(
                "src/file-{index:08}-{}/lib.rs",
                "x".repeat(padding)
            ))
        })
        .collect::<Vec<_>>();
    let started = Instant::now();
    let (rows, bytes) = store
        .fold_ownership_edit_overlaps(
            scope(),
            &files,
            None,
            (0usize, 0usize),
            |(rows, bytes), overlap| (rows + 1, bytes + overlap.owned_glob.len()),
        )
        .map_err(|error| error.to_string())?;
    Ok(format!(
        "batch_edit_overlaps files={file_count} rows={rows} bytes={bytes} elapsed_ms={:.3}",
        started.elapsed().as_secs_f64() * 1000.0
    ))
}

fn json_selective_edit_overlaps(root: &Path) -> Result<String, String> {
    let connection =
        rusqlite::Connection::open(sqlite_db(root)).map_err(|error| error.to_string())?;
    let target = selective_target(env_usize("CONTEXT_BENCH_OWNERSHIP_LEN", 147_456));
    let target = target.to_string_lossy().into_owned();
    let started = Instant::now();
    let mut statement = connection
        .prepare(
            "SELECT json_extract(ownership.owned_globs_json, '$[' || ownership_glob_index.glob_index || ']')
             FROM ownership_glob_index
             JOIN ownership ON ownership.scope = ownership_glob_index.scope
                AND ownership.worker = ownership_glob_index.worker
             WHERE ownership_glob_index.scope = ?1 AND ownership_glob_index.root_component = 'src'
             ORDER BY ownership_glob_index.worker, ownership_glob_index.glob_index",
        )
        .map_err(|error| error.to_string())?;
    let mut rows = statement
        .query(params![scope().storage_key()])
        .map_err(|error| error.to_string())?;
    let mut matched = 0usize;
    let mut bytes = 0usize;
    while let Some(row) = rows.next().map_err(|error| error.to_string())? {
        let glob = row
            .get::<_, Option<String>>(0)
            .map_err(|error| error.to_string())?
            .unwrap_or_default();
        if globset::Glob::new(&glob)
            .map(|glob| glob.compile_matcher().is_match(&target))
            .unwrap_or(false)
        {
            matched += 1;
            bytes += glob.len();
        }
    }
    Ok(format!(
        "json_selective_edit_overlaps rows={matched} bytes={bytes} elapsed_ms={:.3}",
        started.elapsed().as_secs_f64() * 1000.0
    ))
}

fn legacy_selective_edit_overlaps(root: &Path) -> Result<String, String> {
    let connection =
        rusqlite::Connection::open(sqlite_db(root)).map_err(|error| error.to_string())?;
    let target = selective_target(env_usize("CONTEXT_BENCH_OWNERSHIP_LEN", 147_456));
    let target = target.to_string_lossy().into_owned();
    let started = Instant::now();
    let mut statement = connection
        .prepare(
            "SELECT ownership_glob_index.worker, ownership_glob_index.glob_index,
                    json_extract(ownership.owned_globs_json, '$[' || ownership_glob_index.glob_index || ']')
             FROM ownership_glob_index
             JOIN ownership ON ownership.scope = ownership_glob_index.scope
                AND ownership.worker = ownership_glob_index.worker
             WHERE ownership_glob_index.scope = ?1 AND ownership_glob_index.root_component = 'src'
             ORDER BY ownership_glob_index.worker, ownership_glob_index.glob_index",
        )
        .map_err(|error| error.to_string())?;
    let mut rows = statement
        .query(params![scope().storage_key()])
        .map_err(|error| error.to_string())?;
    let mut matched = 0usize;
    let mut bytes = 0usize;
    while let Some(row) = rows.next().map_err(|error| error.to_string())? {
        let glob = row
            .get::<_, Option<String>>(2)
            .map_err(|error| error.to_string())?
            .unwrap_or_default();
        if globset::Glob::new(&glob)
            .map(|glob| glob.compile_matcher().is_match(&target))
            .unwrap_or(false)
        {
            matched += 1;
            bytes += glob.len();
        }
    }
    Ok(format!(
        "legacy_selective_edit_overlaps rows={matched} bytes={bytes} elapsed_ms={:.3}",
        started.elapsed().as_secs_f64() * 1000.0
    ))
}

fn edit_overlap_file(glob_len: usize) -> String {
    format!("src/{}/lib.rs", "x".repeat(glob_len))
}

fn seed_edit_overlaps(root: &Path, workers: usize, glob_len: usize) -> Result<String, String> {
    let started = Instant::now();
    fs::create_dir_all(root.join("sqlite")).map_err(|error| error.to_string())?;
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    drop(store);
    let connection =
        rusqlite::Connection::open(sqlite_db(root)).map_err(|error| error.to_string())?;
    let transaction = connection
        .unchecked_transaction()
        .map_err(|error| error.to_string())?;
    let changed = edit_overlap_file(glob_len);
    let globs_json = format!("[\"{changed}\"]");
    let globs_preview = changed.chars().take(160).collect::<String>();
    let literal_prefix = changed.chars().take(256).collect::<String>();
    {
        let mut insert = transaction
            .prepare(
                "INSERT INTO ownership(
                    scope, worker, worker_label, worktree_path, branch, owned_globs_json,
                    owned_globs_preview, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, ?7)",
            )
            .map_err(|error| error.to_string())?;
        let mut insert_index = transaction
            .prepare(
                "INSERT INTO ownership_glob_index(
                    scope, root_component, worker, glob_index, literal_prefix, required_literal
                 ) VALUES (?1, 'src', ?2, 0, ?3, ?4)",
            )
            .map_err(|error| error.to_string())?;
        let mut insert_value = transaction
            .prepare(
                "INSERT INTO ownership_glob_values(scope, worker, glob_index, owned_glob)
                 VALUES (?1, ?2, 0, ?3)",
            )
            .map_err(|error| error.to_string())?;
        let scope = scope().storage_key();
        for index in 0..workers {
            let worker = format!("00000000-0000-0000-0000-{index:012x}");
            insert
                .execute(params![
                    scope,
                    worker,
                    format!("worker-{index:08}"),
                    format!("/tmp/worktree-{index:08}"),
                    globs_json,
                    globs_preview,
                    index as i64
                ])
                .map_err(|error| error.to_string())?;
            insert_index
                .execute(params![
                    scope,
                    worker,
                    literal_prefix,
                    bench_required_literal(&changed)
                ])
                .map_err(|error| error.to_string())?;
            insert_value
                .execute(params![scope, worker, changed])
                .map_err(|error| error.to_string())?;
        }
    }
    transaction.commit().map_err(|error| error.to_string())?;
    Ok(format!(
        "seeded edit_overlaps={workers} glob_len={glob_len} elapsed_ms={:.3}",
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
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let mut bytes = 0usize;
    for key in lookup_keys(entries, lookups) {
        bytes += store
            .entry(scope(), &key)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("missing {key}"))?
            .value
            .len();
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "sqlite_lookup lookups={lookups} bytes={bytes} total_ms={:.3} per_lookup_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1_000_000.0 / lookups as f64
    ))
}

fn borrowed_entry_lookup(root: &Path, entries: usize, lookups: usize) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let mut bytes = 0usize;
    for key in lookup_keys(entries, lookups) {
        bytes += store
            .with_entry(scope(), &key, |_metadata, value| value.len())
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("missing {key}"))?;
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "borrowed_entry_lookup lookups={lookups} bytes={bytes} total_ms={:.3} per_lookup_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1_000_000.0 / lookups as f64
    ))
}

fn chunked_entry_lookup(root: &Path, entries: usize, lookups: usize) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let mut bytes = 0usize;
    for key in lookup_keys(entries, lookups) {
        bytes += store
            .stream_entry_chunks(
                scope(),
                &key,
                0usize,
                |bytes, _metadata| bytes,
                |bytes, chunk| bytes + chunk.len(),
            )
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("missing {key}"))?;
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "chunked_entry_lookup lookups={lookups} bytes={bytes} total_ms={:.3} per_lookup_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1_000_000.0 / lookups as f64
    ))
}

fn naive_lookup(root: &Path, entries: usize, lookups: usize) -> Result<String, String> {
    let started = Instant::now();
    let mut bytes = 0usize;
    for key in lookup_keys(entries, lookups) {
        let data = fs::read(naive_file(root)).map_err(|error| error.to_string())?;
        let context: NaiveContext =
            serde_json::from_slice(&data).map_err(|error| error.to_string())?;
        bytes += context
            .entries
            .get(&key)
            .ok_or_else(|| format!("missing {key}"))?
            .len();
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "naive_lookup lookups={lookups} bytes={bytes} total_ms={:.3} per_lookup_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1_000_000.0 / lookups as f64
    ))
}

fn sqlite_scan(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let (rows, bytes) = store
        .fold_entries(scope(), (0usize, 0usize), |(rows, bytes), entry| {
            (rows + 1, bytes + entry.key.len() + entry.value.len())
        })
        .map_err(|error| error.to_string())?;
    let elapsed = started.elapsed();
    Ok(format!(
        "sqlite_scan rows={rows} bytes={bytes} elapsed_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0
    ))
}

fn naive_scan(root: &Path) -> Result<String, String> {
    let started = Instant::now();
    let data = fs::read(naive_file(root)).map_err(|error| error.to_string())?;
    let context: NaiveContext = serde_json::from_slice(&data).map_err(|error| error.to_string())?;
    let bytes = context
        .entries
        .iter()
        .map(|(key, value)| key.len() + value.len())
        .sum::<usize>();
    let elapsed = started.elapsed();
    Ok(format!(
        "naive_scan rows={} bytes={bytes} elapsed_ms={:.3}",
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
    for _ in 0..100 {
        bytes += store
            .render_preamble(scope(), 4096)
            .map_err(|error| error.to_string())?
            .len();
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "sqlite_handoff_preamble renders=100 bytes={bytes} total_ms={:.3} per_render_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 10_000.0
    ))
}

fn full_handoff_preamble(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let mut bytes = 0usize;
    for _ in 0..10 {
        let handoffs = store.handoffs(scope()).map_err(|error| error.to_string())?;
        bytes += handoffs
            .iter()
            .take(3)
            .map(|handoff| handoff.summary.len().min(160))
            .sum::<usize>();
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "full_handoff_preamble renders=10 bytes={bytes} total_ms={:.3} per_render_us={:.3}",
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

fn sqlite_brief_preamble(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let max_bytes = env_usize("CONTEXT_BENCH_PREAMBLE_BYTES", 8192);
    let started = Instant::now();
    let mut bytes = 0usize;
    for _ in 0..1000 {
        bytes += store
            .render_preamble(scope(), max_bytes)
            .map_err(|error| error.to_string())?
            .len();
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "sqlite_brief_preamble renders=1000 bytes={bytes} total_ms={:.3} per_render_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1_000.0
    ))
}

fn full_brief_preamble(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let max_bytes = env_usize("CONTEXT_BENCH_PREAMBLE_BYTES", 8192);
    let started = Instant::now();
    let mut bytes = 0usize;
    for _ in 0..3 {
        let brief = store
            .brief(scope())
            .map_err(|error| error.to_string())?
            .ok_or("missing bench brief")?;
        let mut preamble = String::new();
        preamble.push_str("Goal: ");
        preamble.push_str(&brief.goal);
        preamble.push('\n');
        if !brief.constraints.is_empty() {
            preamble.push_str("Constraints:\n");
            for constraint in &brief.constraints {
                let line = format!("- {constraint}\n");
                if preamble.len() < max_bytes {
                    let remaining = max_bytes - preamble.len();
                    let end = remaining.min(line.len());
                    preamble.push_str(&line[..end]);
                }
            }
        }
        bytes += preamble.len();
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "full_brief_preamble renders=3 bytes={bytes} total_ms={:.3} per_render_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1_000_000.0 / 3.0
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

fn chunked_handoff_scan(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let (rows, bytes) = store
        .fold_handoff_chunk_streams(
            scope(),
            usize::MAX,
            (0usize, 0usize),
            |(rows, bytes), _metadata| (rows + 1, bytes),
            |(rows, bytes), chunk| (rows, bytes + chunk.len()),
        )
        .map_err(|error| error.to_string())?;
    let elapsed = started.elapsed();
    Ok(format!(
        "chunked_handoff_scan rows={rows} bytes={bytes} elapsed_ms={:.3}",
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

fn indexed_edit_overlaps(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let files = vec![PathBuf::from("root-0000/src/lib.rs")];
    let started = Instant::now();
    let mut matches = 0usize;
    for _ in 0..1000 {
        matches += store
            .ownership_edit_overlaps(scope(), &files, None)
            .map_err(|error| error.to_string())?
            .len();
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "indexed_edit_overlaps checks=1000 matches={matches} total_ms={:.3} per_check_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1_000_000.0 / 1000.0
    ))
}

fn collect_edit_overlaps(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let mut matches = 0usize;
    for _ in 0..10 {
        let ownership = store
            .ownership(scope())
            .map_err(|error| error.to_string())?;
        matches += ownership
            .iter()
            .filter(|record| {
                record
                    .globs
                    .iter()
                    .any(|glob| glob.as_ref() == "root-0000/**")
            })
            .count();
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "collect_edit_overlaps checks=10 matches={matches} total_ms={:.3} per_check_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1_000_000.0 / 10.0
    ))
}

fn collect_large_edit_overlaps(root: &Path, glob_len: usize) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let files = vec![PathBuf::from(edit_overlap_file(glob_len))];
    let started = Instant::now();
    let overlaps = store
        .ownership_edit_overlaps(scope(), &files, None)
        .map_err(|error| error.to_string())?;
    let rows = overlaps.len();
    let bytes = overlaps
        .iter()
        .map(|overlap| overlap.owned_glob.len() + overlap.changed_file.len())
        .sum::<usize>();
    let elapsed = started.elapsed();
    Ok(format!(
        "collect_large_edit_overlaps rows={rows} bytes={bytes} elapsed_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0
    ))
}

fn stream_large_edit_overlaps(root: &Path, glob_len: usize) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let files = vec![PathBuf::from(edit_overlap_file(glob_len))];
    let started = Instant::now();
    let (rows, bytes) = store
        .fold_ownership_edit_overlaps(
            scope(),
            &files,
            None,
            (0usize, 0usize),
            |(rows, bytes), overlap| {
                (
                    rows + 1,
                    bytes + overlap.owned_glob.len() + overlap.changed_file.len(),
                )
            },
        )
        .map_err(|error| error.to_string())?;
    let elapsed = started.elapsed();
    Ok(format!(
        "stream_large_edit_overlaps rows={rows} bytes={bytes} elapsed_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0
    ))
}

fn absolute_edit_overlap_file() -> PathBuf {
    PathBuf::from("/tmp/check-worktree/src/no-overlap/lib.rs")
}

fn unrooted_absolute_edit_overlaps(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let files = vec![absolute_edit_overlap_file()];
    let started = Instant::now();
    let mut matches = 0usize;
    for _ in 0..10 {
        matches += store
            .fold_ownership_edit_overlaps(scope(), &files, None, 0usize, |count, _| count + 1)
            .map_err(|error| error.to_string())?;
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "unrooted_absolute_edit_overlaps checks=10 matches={matches} total_ms={:.3} per_check_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1_000_000.0 / 10.0
    ))
}

fn rooted_absolute_edit_overlaps(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let files = vec![absolute_edit_overlap_file()];
    let started = Instant::now();
    let mut matches = 0usize;
    for _ in 0..10 {
        matches += store
            .fold_ownership_edit_overlaps_with_worktree(
                scope(),
                &files,
                Path::new("/tmp/check-worktree"),
                None,
                0usize,
                |count, _| count + 1,
            )
            .map_err(|error| error.to_string())?;
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "rooted_absolute_edit_overlaps checks=10 matches={matches} total_ms={:.3} per_check_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1_000_000.0 / 10.0
    ))
}

fn seed_batch_ownership(root: &Path, workers: usize, glob_len: usize) -> Result<String, String> {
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
                    owned_globs_preview, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, ?7)",
            )
            .map_err(|error| error.to_string())?;
        let mut insert_index = transaction
            .prepare(
                "INSERT INTO ownership_glob_index(
                    scope, root_component, worker, glob_index, literal_prefix, required_literal, worktree_path
                 ) VALUES (?1, 'src', ?2, 0, ?3, ?4, ?5)",
            )
            .map_err(|error| error.to_string())?;
        let mut insert_value = transaction
            .prepare(
                "INSERT INTO ownership_glob_values(scope, worker, glob_index, owned_glob)
                 VALUES (?1, ?2, 0, ?3)",
            )
            .map_err(|error| error.to_string())?;
        let scope = scope().storage_key();
        for index in 0..workers {
            let worker = format!("00000000-0000-0000-0000-{index:012x}");
            let worktree = format!("/tmp/worktree-{index:08}");
            let padding = glob_len.saturating_sub(24);
            let glob = format!("src/group-{index:08}{}/**", "x".repeat(padding));
            let literal_prefix = glob
                .trim_end_matches("/**")
                .chars()
                .take(256)
                .collect::<String>();
            insert
                .execute(params![
                    scope,
                    worker,
                    format!("worker-{index:08}"),
                    worktree,
                    format!("[\"{glob}\"]"),
                    glob.chars().take(160).collect::<String>(),
                    index as i64
                ])
                .map_err(|error| error.to_string())?;
            insert_index
                .execute(params![
                    scope,
                    worker,
                    literal_prefix,
                    bench_required_literal(&glob),
                    worktree
                ])
                .map_err(|error| error.to_string())?;
            insert_value
                .execute(params![scope, worker, glob])
                .map_err(|error| error.to_string())?;
        }
    }
    transaction.commit().map_err(|error| error.to_string())?;
    Ok(format!(
        "seeded batch_ownership={workers} glob_len={glob_len} elapsed_ms={:.3}",
        started.elapsed().as_secs_f64() * 1000.0
    ))
}

fn batch_ownership_overlaps(root: &Path, requested_count: usize) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let requested = (0..requested_count)
        .map(|index| format!("src/request-{index:08}/**"))
        .collect::<Vec<_>>();
    let started = Instant::now();
    let overlaps = store
        .ownership_overlaps(scope(), &requested, None)
        .map_err(|error| error.to_string())?;
    let elapsed = started.elapsed();
    Ok(format!(
        "batch_ownership_overlaps requested={requested_count} rows={} elapsed_ms={:.3}",
        overlaps.len(),
        elapsed.as_secs_f64() * 1000.0
    ))
}

fn unbatched_ownership_overlaps(root: &Path, requested_count: usize) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let requested = (0..requested_count)
        .map(|index| format!("src/request-{index:08}/**"))
        .collect::<Vec<_>>();
    let started = Instant::now();
    let mut rows = 0usize;
    for requested_glob in &requested {
        rows += store
            .ownership_overlaps(scope(), std::slice::from_ref(requested_glob), None)
            .map_err(|error| error.to_string())?
            .len();
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "unbatched_ownership_overlaps requested={requested_count} rows={rows} elapsed_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0
    ))
}

fn indexed_ownership_overlaps(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let requested = vec!["root-0000/**".to_owned()];
    let started = Instant::now();
    let mut matches = 0usize;
    for _ in 0..1000 {
        matches += store
            .ownership_overlaps(scope(), &requested, None)
            .map_err(|error| error.to_string())?
            .len();
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "indexed_ownership_overlaps checks=1000 matches={matches} total_ms={:.3} per_check_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1_000_000.0 / 1000.0
    ))
}

fn collect_ownership_overlaps(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let mut matches = 0usize;
    for _ in 0..10 {
        let ownership = store
            .ownership(scope())
            .map_err(|error| error.to_string())?;
        matches += ownership
            .iter()
            .filter(|record| {
                record
                    .globs
                    .iter()
                    .any(|glob| glob.as_ref() == "root-0000/**")
            })
            .count();
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "collect_ownership_overlaps checks=10 matches={matches} total_ms={:.3} per_check_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1_000_000.0 / 10.0
    ))
}

fn collect_large_ownership_overlaps(root: &Path, glob_len: usize) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let requested = vec![edit_overlap_file(glob_len)];
    let started = Instant::now();
    let overlaps = store
        .ownership_overlaps(scope(), &requested, None)
        .map_err(|error| error.to_string())?;
    let rows = overlaps.len();
    let bytes = overlaps
        .iter()
        .map(|overlap| overlap.owned_glob.len() + overlap.requested_glob.len())
        .sum::<usize>();
    let elapsed = started.elapsed();
    Ok(format!(
        "collect_large_ownership_overlaps rows={rows} bytes={bytes} elapsed_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0
    ))
}

fn stream_large_ownership_overlaps(root: &Path, glob_len: usize) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let requested = vec![edit_overlap_file(glob_len)];
    let started = Instant::now();
    let (rows, bytes) = store
        .fold_ownership_overlaps(
            scope(),
            &requested,
            None,
            (0usize, 0usize),
            |(rows, bytes), overlap| {
                (
                    rows + 1,
                    bytes + overlap.owned_glob.len() + overlap.requested_glob.len(),
                )
            },
        )
        .map_err(|error| error.to_string())?;
    let elapsed = started.elapsed();
    Ok(format!(
        "stream_large_ownership_overlaps rows={rows} bytes={bytes} elapsed_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0
    ))
}

fn claim_overlap_record(glob_len: usize) -> OwnershipRecord {
    OwnershipRecord {
        worker: "00000000-0000-0000-0000-ffffffffffff"
            .parse::<WorkerId>()
            .unwrap(),
        label: WorkerLabel::new("claim-bench"),
        worktree: PathBuf::from("/tmp/claim-worktree"),
        branch: None,
        globs: vec![edit_overlap_file(glob_len).into()],
    }
}

fn collect_claim_overlaps(root: &Path, glob_len: usize) -> Result<String, String> {
    let mut store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let ownership = claim_overlap_record(glob_len);
    let started = Instant::now();
    let overlaps = store
        .claim_ownership(scope(), &ownership)
        .map_err(|error| error.to_string())?;
    let rows = overlaps.len();
    let bytes = overlaps
        .iter()
        .map(|overlap| overlap.owned_glob.len() + overlap.requested_glob.len())
        .sum::<usize>();
    let elapsed = started.elapsed();
    Ok(format!(
        "collect_claim_overlaps rows={rows} bytes={bytes} elapsed_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0
    ))
}

fn stream_claim_overlaps(root: &Path, glob_len: usize) -> Result<String, String> {
    let mut store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let ownership = claim_overlap_record(glob_len);
    let started = Instant::now();
    let (rows, bytes) = store
        .claim_ownership_with_overlap_fold(
            scope(),
            &ownership,
            (0usize, 0usize),
            |(rows, bytes), overlap| {
                (
                    rows + 1,
                    bytes + overlap.owned_glob.len() + overlap.requested_glob.len(),
                )
            },
        )
        .map_err(|error| error.to_string())?;
    let elapsed = started.elapsed();
    Ok(format!(
        "stream_claim_overlaps rows={rows} bytes={bytes} elapsed_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0
    ))
}

fn handoff_overlap_record(glob_len: usize) -> HandoffRecord {
    HandoffRecord {
        worker: "00000000-0000-0000-0000-fffffffffffe"
            .parse::<WorkerId>()
            .unwrap(),
        summary: "handoff bench".into(),
        changed_files: vec![PathBuf::from(edit_overlap_file(glob_len))],
        branch: None,
        verification_status: VerificationStatus::Ok,
        open_questions: Vec::new(),
        updated_at: chrono::Utc::now(),
    }
}

fn collect_handoff_overlaps(root: &Path, glob_len: usize) -> Result<String, String> {
    let mut store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let handoff = handoff_overlap_record(glob_len);
    let label = WorkerLabel::new("handoff-bench");
    let started = Instant::now();
    let overlaps = store
        .record_handoff_with_overlaps(scope(), &handoff, &label)
        .map_err(|error| error.to_string())?;
    let rows = overlaps.len();
    let bytes = overlaps
        .iter()
        .map(|overlap| overlap.owned_glob.len() + overlap.changed_file.len())
        .sum::<usize>();
    let elapsed = started.elapsed();
    Ok(format!(
        "collect_handoff_overlaps rows={rows} bytes={bytes} elapsed_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0
    ))
}

fn stream_handoff_overlaps(root: &Path, glob_len: usize) -> Result<String, String> {
    let mut store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let handoff = handoff_overlap_record(glob_len);
    let label = WorkerLabel::new("handoff-bench");
    let started = Instant::now();
    let (rows, bytes) = store
        .record_handoff_with_overlap_fold(
            scope(),
            &handoff,
            &label,
            (0usize, 0usize),
            |(rows, bytes), overlap| {
                (
                    rows + 1,
                    bytes + overlap.owned_glob.len() + overlap.changed_file.len(),
                )
            },
        )
        .map_err(|error| error.to_string())?;
    let elapsed = started.elapsed();
    Ok(format!(
        "stream_handoff_overlaps rows={rows} bytes={bytes} elapsed_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0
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

fn stream_ownership_parts(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let (rows, bytes) = store
        .fold_ownership_stream(
            scope(),
            (0usize, 0usize),
            |(rows, bytes), _record| (rows + 1, bytes),
            |(rows, bytes), glob| (rows, bytes + glob.len()),
        )
        .map_err(|error| error.to_string())?;
    let elapsed = started.elapsed();
    Ok(format!(
        "stream_ownership_parts rows={rows} bytes={bytes} elapsed_ms={:.3}",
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

fn preview_entry_list(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let mut rows = 0usize;
    let mut bytes = 0usize;
    for _ in 0..1000 {
        let (scan_rows, scan_bytes) = store
            .fold_entry_previews(scope(), (0usize, 0usize), |(rows, bytes), entry| {
                (
                    rows + 1,
                    bytes + entry.key.len() + entry.value_preview.len(),
                )
            })
            .map_err(|error| error.to_string())?;
        rows += scan_rows;
        bytes += scan_bytes;
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "preview_entry_list scans=1000 rows={rows} bytes={bytes} total_ms={:.3} per_scan_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1_000_000.0 / 1000.0
    ))
}

fn collect_entry_list(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let mut rows = 0usize;
    let mut bytes = 0usize;
    for _ in 0..10 {
        let entries = store.entries(scope()).map_err(|error| error.to_string())?;
        rows += entries.len();
        bytes += entries
            .iter()
            .map(|entry| entry.key.len() + entry.value.len())
            .sum::<usize>();
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "collect_entry_list scans=10 rows={rows} bytes={bytes} total_ms={:.3} per_scan_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1_000_000.0 / 10.0
    ))
}

fn borrowed_entry_list(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let mut rows = 0usize;
    let mut bytes = 0usize;
    for _ in 0..10 {
        let (scan_rows, scan_bytes) = store
            .fold_borrowed_entries(
                scope(),
                (0usize, 0usize),
                |(rows, bytes), key, _metadata, value| (rows + 1, bytes + key.len() + value.len()),
            )
            .map_err(|error| error.to_string())?;
        rows += scan_rows;
        bytes += scan_bytes;
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "borrowed_entry_list scans=10 rows={rows} bytes={bytes} total_ms={:.3} per_scan_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1_000_000.0 / 10.0
    ))
}

fn chunked_entry_list(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let mut rows = 0usize;
    let mut bytes = 0usize;
    for _ in 0..10 {
        let (scan_rows, scan_bytes) = store
            .fold_entry_chunk_streams(
                scope(),
                (0usize, 0usize),
                |(rows, bytes), key, _metadata| (rows + 1, bytes + key.len()),
                |(rows, bytes), chunk| (rows, bytes + chunk.len()),
            )
            .map_err(|error| error.to_string())?;
        rows += scan_rows;
        bytes += scan_bytes;
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "chunked_entry_list scans=10 rows={rows} bytes={bytes} total_ms={:.3} per_scan_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1_000_000.0 / 10.0
    ))
}

fn sqlite_list(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let (rows, bytes) = store
        .fold_entry_keys(scope(), (0usize, 0usize), |(rows, bytes), key, _version| {
            (rows + 1, bytes + key.len())
        })
        .map_err(|error| error.to_string())?;
    let elapsed = started.elapsed();
    Ok(format!(
        "sqlite_list rows={rows} key_bytes={bytes} elapsed_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0
    ))
}

fn naive_list(root: &Path) -> Result<String, String> {
    let started = Instant::now();
    let data = fs::read(naive_file(root)).map_err(|error| error.to_string())?;
    let context: NaiveContext = serde_json::from_slice(&data).map_err(|error| error.to_string())?;
    let bytes = context.entries.keys().map(String::len).sum::<usize>();
    let elapsed = started.elapsed();
    Ok(format!(
        "naive_list rows={} key_bytes={bytes} elapsed_ms={:.3}",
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

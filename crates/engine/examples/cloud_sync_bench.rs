use hl_engine::cloud::{
    CloudSessionDirectory, CloudWorkerCache, CloudWorkerCacheSet, DevinMessage, DevinSessionStatus,
    MessagePageMetadata, MessagePageParser, MessageTail, Page, WorkerStatusSnapshot,
};
use std::fs::{self, File};
use std::hint::black_box;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).map(String::as_str).unwrap_or("help");
    let result = match mode {
        "generate" => generate(
            args.get(2)
                .map(PathBuf::from)
                .expect("generate needs a directory"),
        ),
        "naive" => naive(
            Path::new(args.get(2).expect("naive needs full.json")),
            args.get(3)
                .and_then(|value| value.parse().ok())
                .unwrap_or(100),
        ),
        "naive-value" => naive_value(
            Path::new(args.get(2).expect("naive-value needs full.json")),
            args.get(3)
                .and_then(|value| value.parse().ok())
                .unwrap_or(100),
        ),
        "optimized" => optimized(
            Path::new(args.get(2).expect("optimized needs a directory")),
            args.get(3)
                .and_then(|value| value.parse().ok())
                .unwrap_or(100),
            false,
        ),
        "optimized-steady" => optimized(
            Path::new(args.get(2).expect("optimized-steady needs a directory")),
            args.get(3)
                .and_then(|value| value.parse().ok())
                .unwrap_or(100),
            true,
        ),
        "stream-naive" => stream_naive(),
        "stream-optimized" => stream_optimized(),
        "cache-lookup-naive" => cache_lookup(false),
        "cache-lookup-optimized" => cache_lookup(true),
        "sessions-generate" => sessions_generate(
            args.get(2)
                .map(PathBuf::from)
                .expect("sessions-generate needs a directory"),
        ),
        "sessions-naive" => sessions_naive(
            Path::new(args.get(2).expect("sessions-naive needs a directory")),
            args.get(3)
                .and_then(|value| value.parse().ok())
                .unwrap_or(100),
        ),
        "sessions-optimized" => sessions_optimized(
            Path::new(args.get(2).expect("sessions-optimized needs a directory")),
            args.get(3)
                .and_then(|value| value.parse().ok())
                .unwrap_or(100),
            false,
        ),
        "sessions-optimized-steady" => sessions_optimized(
            Path::new(
                args.get(2)
                    .expect("sessions-optimized-steady needs a directory"),
            ),
            args.get(3)
                .and_then(|value| value.parse().ok())
                .unwrap_or(100),
            true,
        ),
        _ => {
            eprintln!(
                "usage: cloud_sync_bench generate <dir> | naive <full.json> [rounds] | naive-value <full.json> [rounds] | optimized <dir> [rounds] | optimized-steady <dir> [rounds] | stream-naive | stream-optimized | cache-lookup-naive | cache-lookup-optimized | sessions-generate <dir> | sessions-naive <dir> [rounds] | sessions-optimized <dir> [rounds] | sessions-optimized-steady <dir> [rounds]"
            );
            std::process::exit(2);
        }
    };
    if let Err(error) = result {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn generate(dir: PathBuf) -> Result<(), String> {
    let initial = usize_env("HL_CLOUD_BENCH_INITIAL", 200_000);
    let rounds = usize_env("HL_CLOUD_BENCH_ROUNDS", 200);
    let new_per_round = usize_env("HL_CLOUD_BENCH_NEW_PER_ROUND", 20);
    let overlap = usize_env("HL_CLOUD_BENCH_OVERLAP", 199);
    let message_len = usize_env("HL_CLOUD_BENCH_MESSAGE_LEN", 96);
    fs::create_dir_all(&dir)
        .map_err(|error| format!("could not create bench directory: {error}"))?;
    let total = initial + rounds * new_per_round;
    write_page(&dir.join("full.json"), 0, total, message_len)?;
    for round in 0..rounds {
        let before = initial + round * new_per_round;
        let start = before.saturating_sub(overlap);
        let end = before + new_per_round;
        write_page(
            &dir.join(format!("inc-{round:04}.json")),
            start,
            end,
            message_len,
        )?;
    }
    println!(
        "generated dir={} total_messages={total} rounds={rounds} incremental_overlap={overlap} new_per_round={new_per_round} message_len={message_len}",
        dir.display()
    );
    Ok(())
}

fn usize_env(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn write_page(path: &Path, start: usize, end: usize, message_len: usize) -> Result<(), String> {
    let mut file = File::create(path)
        .map_err(|error| format!("could not create {}: {error}", path.display()))?;
    file.write_all(b"{\"items\":[").map_err(write_error)?;
    let filler = "x".repeat(message_len);
    for index in start..end {
        if index != start {
            file.write_all(b",").map_err(write_error)?;
        }
        let source = if index % 3 == 0 { "user" } else { "devin" };
        write!(
            file,
            "{{\"event_id\":\"event-{index}\",\"source\":\"{source}\",\"message\":\"{filler}-{index}\",\"created_at\":{}}}",
            1_800_000_000 + index as i64
        )
        .map_err(write_error)?;
    }
    file.write_all(b"],\"has_next_page\":false,\"end_cursor\":null}")
        .map_err(write_error)?;
    Ok(())
}

fn write_error(error: std::io::Error) -> String {
    format!("could not write benchmark fixture: {error}")
}

fn naive(path: &Path, rounds: usize) -> Result<(), String> {
    let start = Instant::now();
    let mut checksum = 0usize;
    let mut messages = 0usize;
    for _ in 0..rounds {
        let bytes = fs::read(path).map_err(|error| format!("could not read fixture: {error}"))?;
        let page: Page<DevinMessage> = serde_json::from_slice(&bytes)
            .map_err(|error| format!("could not parse fixture: {error}"))?;
        messages = page.items.len();
        checksum = page.items.iter().fold(checksum, |sum, message| {
            sum ^ message.message.len() ^ message.event_id.len()
        });
        black_box((&page, checksum));
    }
    println!(
        "naive rounds={rounds} messages_per_round={messages} checksum={checksum} elapsed_ms={:.3}",
        start.elapsed().as_secs_f64() * 1000.0
    );
    Ok(())
}

fn naive_value(path: &Path, rounds: usize) -> Result<(), String> {
    let start = Instant::now();
    let mut checksum = 0usize;
    let mut messages = 0usize;
    for _ in 0..rounds {
        let bytes = fs::read(path).map_err(|error| format!("could not read fixture: {error}"))?;
        let page: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|error| format!("could not parse fixture: {error}"))?;
        messages = page["items"].as_array().map_or(0, Vec::len);
        checksum ^= messages;
        black_box((&page, checksum));
    }
    println!(
        "naive_value rounds={rounds} messages_per_round={messages} checksum={checksum} elapsed_ms={:.3}",
        start.elapsed().as_secs_f64() * 1000.0
    );
    Ok(())
}

fn optimized(dir: &Path, rounds: usize, steady_state: bool) -> Result<(), String> {
    let start = Instant::now();
    let tail = MessageTail::new(64, 64 * 1024);
    let mut cache = CloudWorkerCache::new(tail);
    let mut updated_at = 1_800_000_000i64;
    let snapshot = |updated_at| WorkerStatusSnapshot {
        updated_at,
        status: DevinSessionStatus::Running,
        status_detail: None,
    };
    assert!(cache.begin_session_sync(snapshot(updated_at)));
    let metadata = stream_file(&dir.join("full.json"), cache.tail_mut())?;
    cache.finish_message_sync();
    let mut incremental_bytes = 0u64;
    for round in 0..rounds {
        if !steady_state {
            updated_at += 1;
        }
        if cache.begin_session_sync(snapshot(updated_at)) {
            let file = dir.join(format!("inc-{:04}.json", round % rounds.max(1)));
            incremental_bytes = incremental_bytes.saturating_add(
                file.metadata()
                    .map_err(|error| format!("could not stat incremental fixture: {error}"))?
                    .len(),
            );
            stream_file(&file, cache.tail_mut())?;
        }
        cache.finish_message_sync();
    }
    let stats = cache.tail().stats();
    let latest = cache
        .tail()
        .latest()
        .map(|message| message.event_id.len())
        .unwrap_or(0);
    black_box((latest, stats));
    println!(
        "optimized mode={} rounds={rounds} backfill_messages={} incremental_bytes={incremental_bytes} kept_messages={} kept_bytes={} duplicates={} elapsed_ms={:.3}",
        if steady_state { "steady" } else { "active" },
        metadata.items_seen,
        stats.kept_messages,
        stats.kept_bytes,
        stats.duplicate_messages,
        start.elapsed().as_secs_f64() * 1000.0
    );
    Ok(())
}

fn stream_shape() -> (usize, usize, usize) {
    (
        usize_env("HL_STREAM_BENCH_MESSAGES", 1_000_000),
        usize_env("HL_STREAM_BENCH_CHUNKS", 4),
        usize_env("HL_STREAM_BENCH_CHUNK_LEN", 64),
    )
}

fn cache_lookup(indexed: bool) -> Result<(), String> {
    let workers = usize_env("HL_CACHE_BENCH_WORKERS", 20_000);
    let rounds = usize_env("HL_CACHE_BENCH_ROUNDS", 10_000);
    let mut caches = CloudWorkerCacheSet::default();
    for index in 0..workers {
        caches.ensure(&format!("devin-{index}"));
    }
    let needle = format!("devin-{}", workers - 1);
    let start = Instant::now();
    let mut found = 0usize;
    for _ in 0..rounds {
        let hit = if indexed {
            caches.get(&needle).is_some()
        } else {
            caches
                .workers()
                .iter()
                .find(|(session_id, _)| session_id.as_ref() == needle)
                .is_some()
        };
        found += usize::from(hit);
    }
    black_box(found);
    println!(
        "cache_lookup indexed={indexed} workers={workers} rounds={rounds} found={found} elapsed_ms={:.3}",
        start.elapsed().as_secs_f64() * 1000.0
    );
    Ok(())
}

fn stream_naive() -> Result<(), String> {
    let start = Instant::now();
    let (messages, chunks, chunk_len) = stream_shape();
    let chunk = "x".repeat(chunk_len);
    let mut retained = std::collections::HashMap::<String, String>::new();
    for message in 0..messages {
        let event_id = format!("acp:devin-bench:agent-message:message-{message}");
        for _ in 0..chunks {
            if let Some(text) = retained.get_mut(&event_id) {
                text.push_str(&chunk);
            } else {
                retained.insert(event_id.clone(), chunk.clone());
            }
        }
    }
    let retained_bytes = retained
        .iter()
        .map(|(event_id, text)| event_id.len() + text.len())
        .sum::<usize>();
    let checksum = retained.len() ^ retained_bytes;
    black_box((&retained, checksum));
    println!(
        "stream_naive messages={messages} chunks_per_message={chunks} chunk_len={chunk_len} retained_messages={} retained_bytes={retained_bytes} checksum={checksum} elapsed_ms={:.3}",
        retained.len(),
        start.elapsed().as_secs_f64() * 1000.0
    );
    Ok(())
}

fn stream_optimized() -> Result<(), String> {
    let start = Instant::now();
    let (messages, chunks, chunk_len) = stream_shape();
    let chunk = "x".repeat(chunk_len);
    let mut tail = MessageTail::new(128, 128 * 1024);
    for message in 0..messages {
        let event_id = format!("acp:devin-bench:agent-message:message-{message}");
        for _ in 0..chunks {
            tail.append_live(&event_id, hl_engine::cloud::MessageSource::Devin, &chunk, 0);
        }
    }
    let stats = tail.stats();
    let checksum = stats.kept_messages ^ stats.kept_bytes ^ stats.duplicate_messages;
    black_box((&tail, checksum));
    println!(
        "stream_optimized messages={messages} chunks_per_message={chunks} chunk_len={chunk_len} retained_messages={} retained_bytes={} duplicates={} checksum={checksum} elapsed_ms={:.3}",
        stats.kept_messages,
        stats.kept_bytes,
        stats.duplicate_messages,
        start.elapsed().as_secs_f64() * 1000.0
    );
    Ok(())
}

fn sessions_generate(dir: PathBuf) -> Result<(), String> {
    let sessions = usize_env("HL_CLOUD_BENCH_SESSIONS", 100_000);
    let rounds = usize_env("HL_CLOUD_BENCH_ROUNDS", 500);
    let page_size = usize_env("HL_CLOUD_BENCH_SESSION_PAGE_SIZE", 200).max(1);
    let updates_per_round = usize_env("HL_CLOUD_BENCH_SESSION_UPDATES_PER_ROUND", 20);
    let overlap = usize_env("HL_CLOUD_BENCH_SESSION_OVERLAP", 20);
    let active_percent = usize_env("HL_CLOUD_BENCH_ACTIVE_PERCENT", 1);
    fs::create_dir_all(&dir)
        .map_err(|error| format!("could not create bench directory: {error}"))?;

    let pages = sessions.div_ceil(page_size);
    for page in 0..pages {
        let start = page * page_size;
        let end = (start + page_size).min(sessions);
        write_session_page(
            &dir.join(format!("sess-full-{page:04}.json")),
            start,
            end,
            active_percent,
            1_800_000_000,
        )?;
    }
    for round in 0..rounds {
        write_session_update_page(
            &dir.join(format!("sess-inc-{round:04}.json")),
            round,
            updates_per_round,
            overlap,
            1_800_000_000,
            1_800_000_000 + round as i64,
        )?;
    }
    println!(
        "sessions generated dir={} sessions={sessions} pages={pages} rounds={rounds} page_size={page_size} updates_per_round={updates_per_round} overlap={overlap} active_percent={active_percent}",
        dir.display()
    );
    Ok(())
}

fn write_session_page(
    path: &Path,
    start: usize,
    end: usize,
    active_percent: usize,
    base_time: i64,
) -> Result<(), String> {
    let mut file = File::create(path)
        .map_err(|error| format!("could not create {}: {error}", path.display()))?;
    file.write_all(b"{\"items\":[").map_err(write_error)?;
    for index in start..end {
        if index != start {
            file.write_all(b",").map_err(write_error)?;
        }
        let active = index % 100 < active_percent.min(100);
        let status = if active { "running" } else { "exit" };
        let detail = if active { "working" } else { "finished" };
        write!(
            file,
            "{{\"session_id\":\"devin-{index}\",\"url\":\"https://app.devin.ai/sessions/devin-{index}\",\"status\":\"{status}\",\"status_detail\":\"{detail}\",\"title\":\"orchestrated worker {index}\",\"tags\":[\"orchestrated\"],\"org_id\":\"org-bench\",\"user_id\":\"user-bench\",\"child_session_ids\":[],\"created_at\":{},\"updated_at\":{},\"acus_consumed\":1.25,\"pull_requests\":[],\"is_archived\":{}}}",
            base_time + index as i64,
            base_time + index as i64,
            !active
        )
        .map_err(write_error)?;
    }
    file.write_all(b"],\"has_next_page\":false,\"end_cursor\":null}")
        .map_err(write_error)?;
    Ok(())
}

fn write_session_update_page(
    path: &Path,
    _round: usize,
    updates_per_round: usize,
    overlap: usize,
    overlap_updated_at: i64,
    updated_at: i64,
) -> Result<(), String> {
    let mut file = File::create(path)
        .map_err(|error| format!("could not create {}: {error}", path.display()))?;
    file.write_all(b"{\"items\":[").map_err(write_error)?;
    let count = updates_per_round + overlap;
    for index in 0..count {
        if index != 0 {
            file.write_all(b",").map_err(write_error)?;
        }
        // Incremental scans mostly report repeated updates to existing workers.
        // Keeping the id space bounded models that steady-state overlap instead
        // of incorrectly treating every changed session as a newly spawned worker.
        let serial = index % (updates_per_round + overlap).max(1);
        let session_updated_at = if index < updates_per_round {
            updated_at
        } else {
            overlap_updated_at
        };
        write!(
            file,
            "{{\"session_id\":\"devin-update-{serial}\",\"url\":\"https://app.devin.ai/sessions/devin-update-{serial}\",\"status\":\"running\",\"status_detail\":\"working\",\"title\":\"changed worker {serial}\",\"tags\":[\"orchestrated\"],\"org_id\":\"org-bench\",\"created_at\":{session_updated_at},\"updated_at\":{session_updated_at},\"acus_consumed\":0.25,\"pull_requests\":[],\"is_archived\":false}}"
        )
        .map_err(write_error)?;
    }
    file.write_all(b"],\"has_next_page\":false,\"end_cursor\":null}")
        .map_err(write_error)?;
    Ok(())
}

fn session_full_pages(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut pages: Vec<_> = fs::read_dir(dir)
        .map_err(|error| format!("could not read bench directory: {error}"))?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("sess-full-"))
        })
        .collect();
    pages.sort();
    Ok(pages)
}

fn read_session_page(path: &Path) -> Result<Page<hl_engine::cloud::DevinSession>, String> {
    let bytes = fs::read(path).map_err(|error| format!("could not read fixture: {error}"))?;
    sonic_rs::from_slice(&bytes).map_err(|error| format!("could not parse fixture: {error}"))
}

fn sessions_naive(dir: &Path, rounds: usize) -> Result<(), String> {
    let start = Instant::now();
    let pages = session_full_pages(dir)?;
    let mut checksum = 0usize;
    let mut kept = 0usize;
    for _ in 0..rounds {
        let mut directory = Vec::new();
        for path in &pages {
            let page = read_session_page(path)?;
            checksum ^= page.items.len();
            directory.extend(page.items);
        }
        kept = directory.len();
        black_box((&directory, checksum));
    }
    println!(
        "sessions_naive rounds={rounds} pages_per_round={} sessions_per_round={kept} checksum={checksum} elapsed_ms={:.3}",
        pages.len(),
        start.elapsed().as_secs_f64() * 1000.0
    );
    Ok(())
}

fn sessions_optimized(dir: &Path, rounds: usize, steady_state: bool) -> Result<(), String> {
    let start = Instant::now();
    let pages = session_full_pages(dir)?;
    let mut active_workers = CloudSessionDirectory::default();
    let mut scanned_pages = 0usize;
    let mut scanned_sessions = 0usize;
    for path in &pages {
        let page = read_session_page(path)?;
        scanned_pages += 1;
        scanned_sessions += page.items.len();
        for session in page.items {
            active_workers.observe(&session);
        }
    }
    let initial_workers = active_workers.len();
    let mut incremental_bytes = 0u64;
    let mut unchanged_updates = 0usize;
    for round in 0..rounds {
        if steady_state {
            continue;
        }
        let file = dir.join(format!("sess-inc-{:04}.json", round % rounds.max(1)));
        incremental_bytes = incremental_bytes.saturating_add(
            file.metadata()
                .map_err(|error| format!("could not stat incremental fixture: {error}"))?
                .len(),
        );
        scanned_pages += 1;
        let page = read_session_page(&file)?;
        scanned_sessions += page.items.len();
        for session in page.items {
            if !active_workers.observe(&session) {
                unchanged_updates += 1;
            }
        }
    }
    black_box((&active_workers, scanned_sessions));
    println!(
        "sessions_optimized mode={} rounds={rounds} initial_pages={} initial_workers={initial_workers} active_workers={} scanned_pages={scanned_pages} scanned_sessions={scanned_sessions} incremental_bytes={incremental_bytes} unchanged_updates={unchanged_updates} elapsed_ms={:.3}",
        if steady_state { "steady" } else { "active" },
        pages.len(),
        active_workers.len(),
        start.elapsed().as_secs_f64() * 1000.0
    );
    Ok(())
}

fn stream_file(path: &Path, tail: &mut MessageTail) -> Result<MessagePageMetadata, String> {
    let mut file =
        File::open(path).map_err(|error| format!("could not open {}: {error}", path.display()))?;
    let mut parser = MessagePageParser::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut chunk)
            .map_err(|error| format!("could not read {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        parser
            .feed(&chunk[..read], tail)
            .map_err(|error| error.to_string())?;
    }
    parser.finish().map_err(|error| error.to_string())
}

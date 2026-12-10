use hl_engine::cloud::{
    CloudWorkerCache, DevinMessage, DevinSessionStatus, MessagePageMetadata, MessagePageParser,
    MessageTail, Page, WorkerStatusSnapshot,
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
        _ => {
            eprintln!(
                "usage: cloud_sync_bench generate <dir> | naive <full.json> [rounds] | naive-value <full.json> [rounds] | optimized <dir> [rounds] | optimized-steady <dir> [rounds]"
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

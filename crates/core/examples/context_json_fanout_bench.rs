use chrono::Utc;
use hl_core::{ContextEntry, OrchestrationRunId, SharedContext, WorkerId};
use std::hint::black_box;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn peak_rss_bytes() -> usize {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status.lines().find_map(|line| {
                line.strip_prefix("VmHWM:")?
                    .split_whitespace()
                    .next()?
                    .parse::<usize>()
                    .ok()
            })
        })
        .unwrap_or(0)
        * 1024
}

fn context(entries: usize) -> SharedContext {
    let now = Utc::now();
    SharedContext {
        run: Some(OrchestrationRunId::from_u128(1)),
        entries: (0..entries)
            .map(|index| ContextEntry {
                key: Arc::from(format!("contract/decision/{index:08}")),
                value: Arc::from(format!(
                    "shared markdown context entry {index}: {}",
                    "deterministic fan-out payload ".repeat(8)
                )),
                author_worker: Some(WorkerId::from_u128(index as u128 + 1)),
                version: index as u64 + 1,
                updated_at: now,
            })
            .collect(),
        ..SharedContext::default()
    }
}

fn bench_serialize_per_consumer(context: &SharedContext, fanout: usize) -> Duration {
    let start = Instant::now();
    for _ in 0..fanout {
        black_box(serde_json::to_string(black_box(context)).unwrap());
    }
    start.elapsed()
}

fn bench_cached_snapshot_json(context: &SharedContext, fanout: usize) -> Duration {
    let snapshot = context.clone().into_snapshot();
    let start = Instant::now();
    for _ in 0..fanout {
        black_box(snapshot.clone().serialized_json());
    }
    start.elapsed()
}

fn memory_serialize_per_consumer(context: &SharedContext, fanout: usize) -> usize {
    let before = peak_rss_bytes();
    let mut payloads = Vec::with_capacity(fanout);
    for _ in 0..fanout {
        payloads.push(serde_json::to_string(context).unwrap());
    }
    black_box(&payloads);
    peak_rss_bytes().saturating_sub(before)
}

fn memory_cached_snapshot_json(context: &SharedContext, fanout: usize) -> usize {
    let before = peak_rss_bytes();
    let snapshot = context.clone().into_snapshot();
    let mut payloads = Vec::with_capacity(fanout);
    for _ in 0..fanout {
        payloads.push(snapshot.clone().serialized_json());
    }
    black_box(&payloads);
    peak_rss_bytes().saturating_sub(before)
}

fn child_memory(mode: &str, entries: usize, fanout: usize) -> usize {
    let exe = std::env::current_exe().unwrap();
    let output = Command::new(exe)
        .arg(mode)
        .arg(entries.to_string())
        .arg(fanout.to_string())
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout)
        .unwrap()
        .trim()
        .strip_prefix("memory_delta_bytes=")
        .unwrap()
        .parse()
        .unwrap()
}

fn ratio(numerator: f64, denominator: f64) -> f64 {
    if denominator == 0.0 {
        f64::INFINITY
    } else {
        numerator / denominator
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 4 {
        let entries: usize = args[2].parse().unwrap();
        let fanout: usize = args[3].parse().unwrap();
        let context = context(entries);
        let bytes = match args[1].as_str() {
            "memory-serialize" => memory_serialize_per_consumer(&context, fanout),
            "memory-cached" => memory_cached_snapshot_json(&context, fanout),
            other => panic!("unknown mode {other}"),
        };
        println!("memory_delta_bytes={bytes}");
        return;
    }

    let entries = std::env::var("BENCH_ENTRIES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(1024);
    let fanout = std::env::var("BENCH_FANOUT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(512);
    let context = context(entries);

    let serialize = bench_serialize_per_consumer(black_box(&context), fanout);
    let cached = bench_cached_snapshot_json(black_box(&context), fanout);
    let serialize_memory = child_memory("memory-serialize", entries, fanout);
    let cached_memory = child_memory("memory-cached", entries, fanout);

    println!(
        "serialize_per_consumer: {:.3} ms, peak_rss_delta={} B",
        serialize.as_secs_f64() * 1000.0,
        serialize_memory
    );
    println!(
        "cached_snapshot_json: {:.3} ms, peak_rss_delta={} B",
        cached.as_secs_f64() * 1000.0,
        cached_memory
    );
    println!(
        "speedup={:.1}x peak_rss_reduction={:.1}x",
        ratio(serialize.as_secs_f64(), cached.as_secs_f64()),
        ratio(serialize_memory as f64, cached_memory as f64)
    );
    println!("entries={entries} fanout={fanout}");
}

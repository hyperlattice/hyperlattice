use chrono::Utc;
use hl_core::{ContextEntry, OrchestrationRunId, SharedContext, WorkerId};
use std::collections::HashMap;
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
                value: Arc::from(format!("shared markdown context entry {index}")),
                author_worker: Some(WorkerId::from_u128(index as u128 + 1)),
                version: index as u64 + 1,
                updated_at: now,
            })
            .collect(),
        ..SharedContext::default()
    }
}

fn lookup_keys(entries: usize, lookups: usize) -> Vec<String> {
    (0..lookups)
        .map(|index| format!("contract/decision/{:08}", index % entries))
        .collect()
}

fn bench_per_consumer_indexes(context: &SharedContext, keys: &[String], fanout: usize) -> Duration {
    let start = Instant::now();
    for _ in 0..fanout {
        let mut index = HashMap::with_capacity(context.entries.len());
        for (position, entry) in context.entries.iter().enumerate() {
            index.insert(entry.key.to_string(), position);
        }
        for key in keys {
            black_box(
                index
                    .get(key.as_str())
                    .map(|position| &context.entries[*position]),
            );
        }
    }
    start.elapsed()
}

fn bench_snapshot_index(context: &SharedContext, keys: &[String], fanout: usize) -> Duration {
    let snapshot = context.clone().into_snapshot();
    let start = Instant::now();
    for _ in 0..fanout {
        let consumer = snapshot.clone();
        for key in keys {
            black_box(consumer.entry(key));
        }
    }
    start.elapsed()
}

fn memory_per_consumer_indexes(context: &SharedContext, fanout: usize) -> usize {
    let before = peak_rss_bytes();
    let mut indexes = Vec::with_capacity(fanout);
    for _ in 0..fanout {
        let mut index = HashMap::with_capacity(context.entries.len());
        for (position, entry) in context.entries.iter().enumerate() {
            index.insert(entry.key.to_string(), position);
        }
        indexes.push(index);
    }
    black_box(&indexes);
    peak_rss_bytes().saturating_sub(before)
}

fn memory_snapshot_index(context: &SharedContext, fanout: usize) -> usize {
    let before = peak_rss_bytes();
    let snapshot = context.clone().into_snapshot();
    let first = context.entries[0].key.to_string();
    black_box(snapshot.entry(&first));
    let mut consumers = Vec::with_capacity(fanout);
    for _ in 0..fanout {
        consumers.push(snapshot.clone());
    }
    black_box(&consumers);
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
            "memory-indexes" => memory_per_consumer_indexes(&context, fanout),
            "memory-snapshot" => memory_snapshot_index(&context, fanout),
            other => panic!("unknown mode {other}"),
        };
        println!("memory_delta_bytes={bytes}");
        return;
    }

    let entries = std::env::var("BENCH_ENTRIES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(16384);
    let fanout = std::env::var("BENCH_FANOUT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(128);
    let lookups = std::env::var("BENCH_LOOKUPS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(64);
    let context = context(entries);
    let keys = lookup_keys(entries, lookups);

    let per_consumer = bench_per_consumer_indexes(black_box(&context), &keys, fanout);
    let snapshot = bench_snapshot_index(black_box(&context), &keys, fanout);
    let per_consumer_memory = child_memory("memory-indexes", entries, fanout);
    let snapshot_memory = child_memory("memory-snapshot", entries, fanout);

    let speedup = ratio(per_consumer.as_secs_f64(), snapshot.as_secs_f64());
    let memory_reduction = ratio(per_consumer_memory as f64, snapshot_memory as f64);
    println!(
        "per_consumer_indexes: {:.3} ms, peak_rss_delta={} B",
        per_consumer.as_secs_f64() * 1000.0,
        per_consumer_memory
    );
    println!(
        "shared_snapshot_index: {:.3} ms, peak_rss_delta={} B",
        snapshot.as_secs_f64() * 1000.0,
        snapshot_memory
    );
    println!("speedup={speedup:.1}x peak_rss_reduction={memory_reduction:.1}x");
    println!("entries={entries} fanout={fanout} lookups_per_consumer={lookups}");
}

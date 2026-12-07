use hl_core::{orchestration_event_json_schema, orchestration_event_json_schema_text};
use std::hint::black_box;
use std::process::Command;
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

fn bench_serialized(fanout: usize, rounds: usize) -> Duration {
    let schema = orchestration_event_json_schema();
    let start = Instant::now();
    for _ in 0..rounds {
        let mut encoded = Vec::with_capacity(fanout);
        for _ in 0..fanout {
            encoded.push(black_box(serde_json::to_string(schema).unwrap()));
        }
        black_box(&encoded);
        drop(encoded);
    }
    start.elapsed()
}

fn bench_cached(fanout: usize, rounds: usize) -> Duration {
    let start = Instant::now();
    for _ in 0..rounds {
        let mut encoded = Vec::with_capacity(fanout);
        for _ in 0..fanout {
            encoded.push(black_box(orchestration_event_json_schema_text()));
        }
        black_box(&encoded);
        drop(encoded);
    }
    start.elapsed()
}

fn memory_serialized(fanout: usize) -> usize {
    let before = peak_rss_bytes();
    let schema = orchestration_event_json_schema();
    let mut encoded = Vec::with_capacity(fanout);
    for _ in 0..fanout {
        encoded.push(serde_json::to_string(schema).unwrap());
    }
    black_box(&encoded);
    peak_rss_bytes().saturating_sub(before)
}

fn memory_cached(fanout: usize) -> usize {
    let before = peak_rss_bytes();
    let mut encoded = Vec::with_capacity(fanout);
    for _ in 0..fanout {
        encoded.push(orchestration_event_json_schema_text());
    }
    black_box(&encoded);
    peak_rss_bytes().saturating_sub(before)
}

fn child_memory(mode: &str, fanout: usize) -> usize {
    let exe = std::env::current_exe().unwrap();
    let output = Command::new(exe)
        .arg(mode)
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
    if args.len() == 3 {
        let fanout: usize = args[2].parse().unwrap();
        let bytes = match args[1].as_str() {
            "memory-serialized" => memory_serialized(fanout),
            "memory-cached" => memory_cached(fanout),
            other => panic!("unknown mode {other}"),
        };
        println!("memory_delta_bytes={bytes}");
        return;
    }

    let fanout = std::env::var("BENCH_FANOUT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(8192);
    let rounds = std::env::var("BENCH_ROUNDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(16);

    let cached_time = bench_cached(fanout, rounds);
    let serialized_time = bench_serialized(fanout, rounds);
    let serialized_memory = child_memory("memory-serialized", fanout);
    let cached_memory = child_memory("memory-cached", fanout);

    println!(
        "workload: distribute serialized orchestration event JSON schema fanout={fanout} rounds={rounds}"
    );
    println!(
        "serialize_per_consumer: {:.3} ms, peak_rss_delta={} B",
        serialized_time.as_secs_f64() * 1000.0,
        serialized_memory
    );
    println!(
        "cached_shared_text: {:.3} ms, peak_rss_delta={} B",
        cached_time.as_secs_f64() * 1000.0,
        cached_memory
    );
    println!(
        "speedup={:.1}x peak_rss_reduction={:.1}x",
        ratio(serialized_time.as_secs_f64(), cached_time.as_secs_f64()),
        ratio(serialized_memory as f64, cached_memory as f64),
    );
}

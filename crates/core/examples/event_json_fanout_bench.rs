use chrono::Utc;
use hl_core::{OrchestrationEvent, OrchestrationRunId, WorkerId};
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

fn event(payload_bytes: usize) -> OrchestrationEvent {
    OrchestrationEvent::worker_output_delta(
        OrchestrationRunId::from_u128(1),
        WorkerId::from_u128(2),
        Arc::from("worker output payload\n".repeat(payload_bytes / 22)),
        Utc::now(),
    )
}

fn bench_serialize_per_subscriber(event: &OrchestrationEvent, fanout: usize) -> Duration {
    let start = Instant::now();
    for _ in 0..fanout {
        black_box(serde_json::to_string(black_box(event)).unwrap());
    }
    start.elapsed()
}

fn bench_cached_event_json(event: &OrchestrationEvent, fanout: usize) -> Duration {
    let start = Instant::now();
    for _ in 0..fanout {
        black_box(event.clone().serialized_json());
    }
    start.elapsed()
}

fn memory_serialize_per_subscriber(event: &OrchestrationEvent, fanout: usize) -> usize {
    let before = peak_rss_bytes();
    let mut payloads = Vec::with_capacity(fanout);
    for _ in 0..fanout {
        payloads.push(serde_json::to_string(event).unwrap());
    }
    black_box(&payloads);
    peak_rss_bytes().saturating_sub(before)
}

fn memory_cached_event_json(event: &OrchestrationEvent, fanout: usize) -> usize {
    let before = peak_rss_bytes();
    let mut payloads = Vec::with_capacity(fanout);
    for _ in 0..fanout {
        payloads.push(event.clone().serialized_json());
    }
    black_box(&payloads);
    peak_rss_bytes().saturating_sub(before)
}

fn child_memory(mode: &str, payload_bytes: usize, fanout: usize) -> usize {
    let exe = std::env::current_exe().unwrap();
    let output = Command::new(exe)
        .arg(mode)
        .arg(payload_bytes.to_string())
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
        let payload_bytes: usize = args[2].parse().unwrap();
        let fanout: usize = args[3].parse().unwrap();
        let event = event(payload_bytes);
        let bytes = match args[1].as_str() {
            "memory-serialize" => memory_serialize_per_subscriber(&event, fanout),
            "memory-cached" => memory_cached_event_json(&event, fanout),
            other => panic!("unknown mode {other}"),
        };
        println!("memory_delta_bytes={bytes}");
        return;
    }

    let payload_bytes = std::env::var("BENCH_PAYLOAD_BYTES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(65536);
    let fanout = std::env::var("BENCH_FANOUT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(2048);
    let event = event(payload_bytes);

    let serialize = bench_serialize_per_subscriber(black_box(&event), fanout);
    let cached = bench_cached_event_json(black_box(&event), fanout);
    let serialize_memory = child_memory("memory-serialize", payload_bytes, fanout);
    let cached_memory = child_memory("memory-cached", payload_bytes, fanout);

    println!(
        "serialize_per_subscriber: {:.3} ms, peak_rss_delta={} B",
        serialize.as_secs_f64() * 1000.0,
        serialize_memory
    );
    println!(
        "cached_event_json: {:.3} ms, peak_rss_delta={} B",
        cached.as_secs_f64() * 1000.0,
        cached_memory
    );
    println!(
        "speedup={:.1}x peak_rss_reduction={:.1}x",
        ratio(serialize.as_secs_f64(), cached.as_secs_f64()),
        ratio(serialize_memory as f64, cached_memory as f64)
    );
    println!("payload_bytes={payload_bytes} fanout={fanout}");
}

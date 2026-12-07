use chrono::Utc;
use hl_core::{OrchestrationEvent, OrchestrationEventKind, OrchestrationRunId, WorkerId};
use std::hint::black_box;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone)]
struct NaiveEvent {
    run: OrchestrationRunId,
    worker: WorkerId,
    text: String,
    at_unix_nanos: i128,
}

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

fn naive_event(payload: &str) -> NaiveEvent {
    NaiveEvent {
        run: OrchestrationRunId::from_u128(1),
        worker: WorkerId::from_u128(2),
        text: payload.to_owned(),
        at_unix_nanos: Utc::now().timestamp_nanos_opt().unwrap_or(0) as i128,
    }
}

fn shared_event(payload: &str) -> OrchestrationEvent {
    OrchestrationEvent::worker_output_delta(
        OrchestrationRunId::from_u128(1),
        WorkerId::from_u128(2),
        Arc::from(payload),
        Utc::now(),
    )
}

fn bench_speed_naive(event: &NaiveEvent, fanout: usize, rounds: usize) -> Duration {
    let start = Instant::now();
    for _ in 0..rounds {
        let mut copies = Vec::with_capacity(fanout);
        for _ in 0..fanout {
            copies.push(black_box(event.clone()));
        }
        black_box(&copies);
        drop(copies);
    }
    start.elapsed()
}

fn bench_speed_shared(event: &OrchestrationEvent, fanout: usize, rounds: usize) -> Duration {
    let start = Instant::now();
    for _ in 0..rounds {
        let mut copies = Vec::with_capacity(fanout);
        for _ in 0..fanout {
            copies.push(black_box(event.clone()));
        }
        black_box(&copies);
        drop(copies);
    }
    start.elapsed()
}

fn memory_naive(payload: &str, fanout: usize) -> usize {
    let before = peak_rss_bytes();
    let event = naive_event(payload);
    let mut copies = Vec::with_capacity(fanout);
    for _ in 0..fanout {
        copies.push(event.clone());
    }
    black_box(&copies);
    peak_rss_bytes().saturating_sub(before)
}

fn memory_shared(payload: &str, fanout: usize) -> usize {
    let before = peak_rss_bytes();
    let event = shared_event(payload);
    let mut copies = Vec::with_capacity(fanout);
    for _ in 0..fanout {
        copies.push(event.clone());
    }
    black_box(&copies);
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
        let payload = "x".repeat(payload_bytes);
        let bytes = match args[1].as_str() {
            "memory-naive" => memory_naive(&payload, fanout),
            "memory-shared" => memory_shared(&payload, fanout),
            other => panic!("unknown mode {other}"),
        };
        println!("memory_delta_bytes={bytes}");
        return;
    }

    let payload_bytes = std::env::var("BENCH_PAYLOAD_BYTES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(16 * 1024);
    let fanout = std::env::var("BENCH_FANOUT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(1024);
    let rounds = std::env::var("BENCH_ROUNDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(16);

    let payload = "x".repeat(payload_bytes);
    let naive = naive_event(&payload);
    let shared = shared_event(&payload);
    black_box((
        naive.run,
        naive.worker,
        naive.text.len(),
        naive.at_unix_nanos,
    ));

    let naive_time = bench_speed_naive(black_box(&naive), fanout, rounds);
    let shared_time = bench_speed_shared(black_box(&shared), fanout, rounds);
    let naive_memory = child_memory("memory-naive", payload_bytes, fanout);
    let shared_memory = child_memory("memory-shared", payload_bytes, fanout);

    println!(
        "workload: clone/broadcast one WorkerOutputDelta payload_bytes={payload_bytes} fanout={fanout} rounds={rounds}"
    );
    println!(
        "type_sizes: naive={} B shared_handle={} B shared_kind={} B",
        std::mem::size_of::<NaiveEvent>(),
        std::mem::size_of::<OrchestrationEvent>(),
        std::mem::size_of::<OrchestrationEventKind>()
    );
    let arc_header = 2 * std::mem::size_of::<usize>();
    let logical_naive = fanout * (std::mem::size_of::<NaiveEvent>() + payload_bytes);
    let logical_shared = fanout * std::mem::size_of::<OrchestrationEvent>()
        + arc_header
        + std::mem::size_of::<OrchestrationEventKind>()
        + arc_header
        + payload_bytes;

    println!(
        "naive_string: {:.3} ms, peak_rss_delta={} B",
        naive_time.as_secs_f64() * 1000.0,
        naive_memory
    );
    println!(
        "shared_arc: {:.3} ms, peak_rss_delta={} B",
        shared_time.as_secs_f64() * 1000.0,
        shared_memory
    );
    println!(
        "logical_copy_bytes: naive={} shared={} reduction={:.1}x",
        logical_naive,
        logical_shared,
        ratio(logical_naive as f64, logical_shared as f64)
    );
    println!(
        "speedup={:.1}x logical_memory_reduction={:.1}x peak_rss_reduction={:.1}x",
        ratio(naive_time.as_secs_f64(), shared_time.as_secs_f64()),
        ratio(logical_naive as f64, logical_shared as f64),
        ratio(naive_memory as f64, shared_memory as f64),
    );
}

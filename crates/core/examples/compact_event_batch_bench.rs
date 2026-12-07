use chrono::{DateTime, Utc};
use hl_core::{
    OrchestrationEvent, OrchestrationEventBatch, OrchestrationRunId, WorkerId, WorkerStatus,
};
use std::hint::black_box;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn at(base: DateTime<Utc>, nanos: i64) -> DateTime<Utc> {
    base + chrono::Duration::nanoseconds(nanos)
}

fn make_batch(events: usize, workers: usize) -> OrchestrationEventBatch {
    let run = OrchestrationRunId::from_u128(1);
    let base = DateTime::from_timestamp_nanos(1_760_000_000_000_000_000);
    let tokens = [
        "the", " code", " works", "\n", "fn", " worker", "()", " =>", " context", " schema",
    ];
    let mut output = Vec::with_capacity(events);
    for index in 0..events {
        let worker = WorkerId::from_u128((index % workers + 1) as u128);
        let at = at(base, index as i64 * 1_000);
        output.push(match index % 20 {
            0 => OrchestrationEvent::worker_status_changed(
                run,
                worker,
                if index % 40 == 0 {
                    WorkerStatus::Running
                } else {
                    WorkerStatus::WaitingForInput
                },
                at,
            ),
            1 => OrchestrationEvent::context_updated(
                run,
                Arc::from("contract/current"),
                Some(worker),
                index as u64,
                at,
            ),
            _ => OrchestrationEvent::worker_output_delta(
                run,
                worker,
                Arc::from(tokens[index % tokens.len()]),
                at,
            ),
        });
    }
    OrchestrationEventBatch::new(run, output)
}

fn encode_json(batch: &OrchestrationEventBatch) -> (Vec<u8>, Duration) {
    let start = Instant::now();
    let mut encoded = Vec::new();
    for event in &batch.events {
        serde_json::to_writer(&mut encoded, event).unwrap();
        encoded.push(b'\n');
    }
    black_box(&encoded);
    (encoded, start.elapsed())
}

fn decode_json(bytes: &[u8]) -> (Vec<OrchestrationEvent>, Duration) {
    let start = Instant::now();
    let text = std::str::from_utf8(bytes).unwrap();
    let events: Vec<OrchestrationEvent> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    black_box(&events);
    (events, start.elapsed())
}

fn encode_compact(batch: &OrchestrationEventBatch) -> (Vec<u8>, Duration) {
    let start = Instant::now();
    let encoded = batch.compact_encode().unwrap();
    black_box(&encoded);
    (encoded, start.elapsed())
}

fn decode_compact(bytes: &[u8]) -> (OrchestrationEventBatch, Duration) {
    let start = Instant::now();
    let decoded = OrchestrationEventBatch::compact_decode(bytes).unwrap();
    black_box(&decoded);
    (decoded, start.elapsed())
}

fn ratio(numerator: f64, denominator: f64) -> f64 {
    if denominator == 0.0 {
        f64::INFINITY
    } else {
        numerator / denominator
    }
}

fn main() {
    let events = std::env::var("BENCH_EVENTS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(8192);
    let workers = std::env::var("BENCH_WORKERS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(16);
    let rounds = std::env::var("BENCH_ROUNDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(32);
    let batch = make_batch(events, workers);

    let (json, _) = encode_json(black_box(&batch));
    let (compact, _) = encode_compact(black_box(&batch));

    let mut json_encode = Duration::ZERO;
    let mut json_decode = Duration::ZERO;
    let mut compact_encode = Duration::ZERO;
    let mut compact_decode = Duration::ZERO;
    for _ in 0..rounds {
        let (encoded, encode_time) = encode_json(black_box(&batch));
        let (_, decode_time) = decode_json(black_box(&encoded));
        json_encode += encode_time;
        json_decode += decode_time;

        let (encoded, encode_time) = encode_compact(black_box(&batch));
        let (_, decode_time) = decode_compact(black_box(&encoded));
        compact_encode += encode_time;
        compact_decode += decode_time;
    }
    let json_encode = json_encode.as_secs_f64() * 1000.0 / rounds as f64;
    let json_decode = json_decode.as_secs_f64() * 1000.0 / rounds as f64;
    let compact_encode = compact_encode.as_secs_f64() * 1000.0 / rounds as f64;
    let compact_decode = compact_decode.as_secs_f64() * 1000.0 / rounds as f64;
    println!(
        "workload: NDJSON vs compact event batch events={events} workers={workers} rounds={rounds}"
    );
    println!(
        "json: bytes={} encode={:.3} ms decode={:.3} ms roundtrip_avg={:.3} ms",
        json.len(),
        json_encode,
        json_decode,
        json_encode + json_decode,
    );
    println!(
        "compact: bytes={} encode={:.3} ms decode={:.3} ms roundtrip_avg={:.3} ms",
        compact.len(),
        compact_encode,
        compact_decode,
        compact_encode + compact_decode,
    );
    println!(
        "encode_speedup={:.1}x decode_speedup={:.1}x roundtrip_speedup={:.1}x memory_reduction={:.1}x",
        ratio(json_encode, compact_encode),
        ratio(json_decode, compact_decode),
        ratio(json_encode + json_decode, compact_encode + compact_decode),
        ratio(json.len() as f64, compact.len() as f64),
    );
}

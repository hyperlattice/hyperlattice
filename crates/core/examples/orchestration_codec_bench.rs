use chrono::{DateTime, Utc};
use hl_core::{
    CompactEventVisitor, CompactTimestamp, OrchestrationEvent, OrchestrationRunId,
    WorkerDescriptor, WorkerDriver, WorkerId, WorkerLabel, WorkerProvider, WorkerStatus,
    encode_event_batch, encode_event_batch_lz4, scan_event_batch, scan_event_batch_lz4,
};
use std::hint::black_box;
use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn base_time() -> DateTime<Utc> {
    DateTime::from_timestamp(1_786_000_000, 123_456_789).unwrap()
}

fn descriptor(worker: WorkerId, index: usize) -> WorkerDescriptor {
    WorkerDescriptor {
        id: worker,
        label: WorkerLabel::new("worker"),
        driver: WorkerDriver::Structured {
            provider: WorkerProvider::Hyperlattice,
            account: None,
            provider_wide_account: false,
            model: Some(Arc::from("devin")),
            effort: Some(Arc::from("high")),
            clear_model: false,
            clear_effort: false,
            session_id: None,
        },
        owns: vec![Arc::from("crates/**")],
        worktree: None,
        branch: Some(Arc::from(format!("worker-{index}"))),
        placement: None,
    }
}

fn events(count: usize, unique_output: bool) -> (OrchestrationRunId, Vec<OrchestrationEvent>) {
    let run = OrchestrationRunId::from_u128(1);
    let workers = (0..32).map(WorkerId::from_u128).collect::<Vec<_>>();
    let mut out = Vec::with_capacity(count + workers.len());
    for (index, worker) in workers.iter().enumerate() {
        out.push(OrchestrationEvent::worker_spawned(
            run,
            descriptor(*worker, index),
            base_time(),
        ));
    }
    for index in 0..count {
        let worker = workers[index % workers.len()];
        let jitter = ((index as i64) * 137) % 307;
        let at = base_time() + chrono::Duration::microseconds((index as i64) * 500 + jitter);
        match index % 20 {
            0 => out.push(OrchestrationEvent::worker_status_changed(
                run,
                worker,
                if index % 40 == 0 {
                    WorkerStatus::Running
                } else {
                    WorkerStatus::WaitingForInput
                },
                at,
            )),
            1 => out.push(OrchestrationEvent::context_updated(
                run,
                Arc::from(format!("decision/{}", index % 128)),
                Some(worker),
                index as u64,
                at,
            )),
            19 => out.push(OrchestrationEvent::worker_completed(
                run,
                worker,
                Some(0),
                at,
            )),
            _ => {
                let text = if unique_output {
                    format!("worker {} processed unique chunk {index:06}\n", index % 32)
                } else {
                    format!(
                        "worker {} processed chunk {:04}\n",
                        index % 32,
                        index % 1024
                    )
                };
                out.push(OrchestrationEvent::worker_output_delta(
                    run,
                    worker,
                    Arc::from(text),
                    at,
                ));
            }
        }
    }
    (run, out)
}

fn encode_ndjson(events: &[OrchestrationEvent]) -> Vec<u8> {
    let mut out = Vec::new();
    for event in events {
        serde_json::to_writer(&mut out, event).unwrap();
        out.write_all(b"\n").unwrap();
    }
    out
}

fn event_checksum(event: &OrchestrationEvent) -> usize {
    match &**event {
        hl_core::OrchestrationEventKind::WorkerOutputDelta { text, .. } => text.len(),
        _ => 1,
    }
}

fn decode_ndjson(bytes: &[u8]) -> usize {
    let mut checksum = 0usize;
    for line in bytes.split(|byte| *byte == b'\n') {
        if line.is_empty() {
            continue;
        }
        let event: OrchestrationEvent = serde_json::from_slice(line).unwrap();
        checksum += black_box(event_checksum(&event));
    }
    checksum
}

struct ScanVisitor {
    checksum: usize,
}

impl CompactEventVisitor for ScanVisitor {
    fn worker_output_delta(&mut self, _worker: WorkerId, text: &str, _at: CompactTimestamp) {
        self.checksum += black_box(text.len());
    }

    fn worker_status_changed(
        &mut self,
        _worker: WorkerId,
        _status: WorkerStatus,
        _at: CompactTimestamp,
    ) {
        self.checksum += black_box(1);
    }

    fn worker_completed(
        &mut self,
        _worker: WorkerId,
        _exit_code: Option<i32>,
        _error: Option<&str>,
        _at: CompactTimestamp,
    ) {
        self.checksum += black_box(1);
    }

    fn context_updated(
        &mut self,
        _key: &str,
        _author_worker: Option<WorkerId>,
        _version: u64,
        _at: CompactTimestamp,
    ) {
        self.checksum += black_box(1);
    }

    fn worker_spawned(&mut self, _worker: &WorkerDescriptor, _at: CompactTimestamp) {
        self.checksum += black_box(1);
    }
}

fn scan_compact(bytes: &[u8]) -> usize {
    let mut visitor = ScanVisitor { checksum: 0 };
    scan_event_batch(bytes, &mut visitor).unwrap();
    visitor.checksum
}

fn scan_compressed(bytes: &[u8]) -> usize {
    let mut visitor = ScanVisitor { checksum: 0 };
    scan_event_batch_lz4(bytes, &mut visitor).unwrap();
    visitor.checksum
}

fn bench<F>(mut f: F) -> Duration
where
    F: FnMut() -> usize,
{
    black_box(f());
    let mut best = Duration::MAX;
    for _ in 0..5 {
        let start = Instant::now();
        black_box(f());
        best = best.min(start.elapsed());
    }
    best
}

fn run_workload(unique_output: bool) {
    let count = std::env::var("EVENTS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(50_000);
    let (run, events) = events(count, unique_output);

    let json_encode_time = bench(|| black_box(encode_ndjson(&events).len()));
    let json = encode_ndjson(&events);
    let compact_encode_time = bench(|| black_box(encode_event_batch(run, &events).unwrap().len()));
    let compact = encode_event_batch(run, &events).unwrap();
    let compressed_encode_time =
        bench(|| black_box(encode_event_batch_lz4(run, &events).unwrap().len()));
    let compressed = encode_event_batch_lz4(run, &events).unwrap();
    assert_eq!(
        hl_core::decode_event_batch_lz4(&compressed).unwrap(),
        compact
    );

    let json_decode_time = bench(|| decode_ndjson(&json));
    let compact_decode_time = bench(|| scan_compact(&compact));
    let compressed_decode_time = bench(|| scan_compressed(&compressed));
    let checksum = decode_ndjson(&json);
    assert_eq!(checksum, scan_compact(&compact));
    assert_eq!(checksum, scan_compressed(&compressed));

    println!(
        "{},{},{},{},{:.2},{},{},{},{:.2},{},{},{},{},{:.2},{:.2}",
        if unique_output {
            "unique-output"
        } else {
            "mixed-repeated"
        },
        events.len(),
        json.len(),
        compact.len(),
        json.len() as f64 / compressed.len() as f64,
        compressed.len(),
        json_encode_time.as_micros(),
        compact_encode_time.as_micros(),
        json_encode_time.as_secs_f64() / compact_encode_time.as_secs_f64(),
        compressed_encode_time.as_micros(),
        json_decode_time.as_micros(),
        compact_decode_time.as_micros(),
        compressed_decode_time.as_micros(),
        json_decode_time.as_secs_f64() / compact_decode_time.as_secs_f64(),
        json_decode_time.as_secs_f64() / compressed_decode_time.as_secs_f64(),
    );
}

fn main() {
    println!(
        "workload,events,json_bytes,compact_bytes,memory_reduction,compressed_bytes,json_encode_us,compact_encode_us,encode_speedup,compressed_encode_us,json_decode_us,compact_decode_us,compressed_decode_us,decode_speedup,compressed_decode_speedup"
    );
    run_workload(false);
    run_workload(true);
}

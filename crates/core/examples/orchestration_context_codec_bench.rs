use chrono::{DateTime, Utc};
use hl_core::{
    CompactTimestamp, ContextEntry, ContextEntryVisitor, HandoffRecord, OrchestrationRunId,
    OwnershipRecord, ProjectId, RunBrief, SharedContext, SharedContextVisitor, VerificationStatus,
    WorkerId, WorkerLabel, decode_shared_context, decode_shared_context_lz4, encode_shared_context,
    encode_shared_context_lz4, scan_shared_context_entries, scan_shared_context_entries_lz4,
    scan_shared_context_lz4,
};
use std::hint::black_box;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn base_time() -> DateTime<Utc> {
    DateTime::from_timestamp(1_786_000_000, 123_456_789).unwrap()
}

fn context(entries: usize, workers: usize, unique_values: bool) -> SharedContext {
    let at = base_time();
    SharedContext {
        run: Some(OrchestrationRunId::from_u128(1)),
        project: Some(ProjectId::from_u128(2)),
        brief: Some(RunBrief {
            goal: Arc::from("implement the unified orchestrator without duplicating worker effort"),
            constraints: vec![
                Arc::from("keep ownership disjoint"),
                Arc::from("write compact context updates"),
                Arc::from("validate the workspace before handoff"),
            ],
            verification_commands: vec![
                Arc::from("cargo fmt --all"),
                Arc::from("cargo clippy --workspace --all-targets -- -D warnings"),
                Arc::from("cargo test --workspace --no-fail-fast"),
            ],
            updated_at: Some(at),
        }),
        ownership: (0..workers)
            .map(|index| OwnershipRecord {
                worker: WorkerId::from_u128(index as u128 + 1),
                label: WorkerLabel::new(format!("worker-{index}")),
                worktree: PathBuf::from(format!("/tmp/hyperlattice/worktrees/worker-{index}")),
                branch: Some(Arc::from(format!("orchestration/worker-{index}"))),
                globs: vec![
                    Arc::from(format!("crates/core/src/worker-{index}/**")),
                    Arc::from(format!("crates/core/tests/worker-{index}/**")),
                ],
            })
            .collect(),
        handoffs: (0..workers)
            .map(|index| HandoffRecord {
                worker: WorkerId::from_u128(index as u128 + 1),
                summary: Arc::from(format!("worker {index} completed its owned orchestration slice")),
                changed_files: (0..8)
                    .map(|file| {
                        PathBuf::from(format!(
                            "/tmp/hyperlattice/worktrees/worker-{index}/crates/core/src/file-{file}.rs"
                        ))
                    })
                    .collect(),
                branch: Some(Arc::from(format!("orchestration/worker-{index}"))),
                verification_status: VerificationStatus::Ok,
                open_questions: vec![Arc::from("none")],
                updated_at: at,
            })
            .collect(),
        entries: (0..entries)
            .map(|index| {
                let key_index = if unique_values { index } else { index % 256 };
                let value_index = if unique_values { index } else { index % 1024 };
                ContextEntry {
                    key: Arc::from(format!("contract/decision/{key_index}")),
                    value: Arc::from(format!(
                        "shared markdown context entry {value_index}: use compact fan-out and preserve ownership"
                    )),
                    author_worker: Some(WorkerId::from_u128((index % workers) as u128 + 1)),
                    version: index as u64 + 1,
                    updated_at: at,
                }
            })
            .collect(),
    }
}

struct EntryScan {
    checksum: usize,
}

impl ContextEntryVisitor for EntryScan {
    fn context_entry(
        &mut self,
        key: &str,
        value: &str,
        _author_worker: Option<WorkerId>,
        version: u64,
        _updated_at: CompactTimestamp,
    ) {
        self.checksum += black_box(key.len() + value.len() + version as usize);
    }
}

fn scan_compact(bytes: &[u8]) -> usize {
    let mut scan = EntryScan { checksum: 0 };
    scan_shared_context_entries(bytes, &mut scan).unwrap();
    scan.checksum
}

fn scan_compressed(bytes: &[u8]) -> usize {
    let mut scan = EntryScan { checksum: 0 };
    scan_shared_context_entries_lz4(bytes, &mut scan).unwrap();
    scan.checksum
}

impl SharedContextVisitor for EntryScan {}

fn scan_full_compressed(bytes: &[u8]) -> usize {
    let mut scan = EntryScan { checksum: 0 };
    scan_shared_context_lz4(bytes, &mut scan).unwrap();
    scan.checksum
}

fn scan_json(bytes: &[u8]) -> usize {
    let context: SharedContext = serde_json::from_slice(bytes).unwrap();
    context
        .entries
        .iter()
        .map(|entry| black_box(entry.key.len() + entry.value.len() + entry.version as usize))
        .sum()
}

fn bench<F, T>(mut f: F) -> Duration
where
    F: FnMut() -> T,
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

fn run_workload(unique_values: bool) {
    let entries = std::env::var("ENTRIES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(100_000);
    let workers = std::env::var("WORKERS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(64);
    let context = context(entries, workers, unique_values);
    let json_encode = bench(|| serde_json::to_vec(black_box(&context)).unwrap());
    let json = serde_json::to_vec(&context).unwrap();
    let compact_encode = bench(|| encode_shared_context(black_box(&context)).unwrap());
    let compact = encode_shared_context(&context).unwrap();
    let compressed_encode = bench(|| encode_shared_context_lz4(black_box(&context)).unwrap());
    let compressed = encode_shared_context_lz4(&context).unwrap();

    let json_decode = bench(|| serde_json::from_slice::<SharedContext>(black_box(&json)).unwrap());
    let compact_decode = bench(|| decode_shared_context(black_box(&compact)).unwrap());
    let compressed_decode = bench(|| decode_shared_context_lz4(black_box(&compressed)).unwrap());
    assert_eq!(
        serde_json::from_slice::<SharedContext>(&json).unwrap(),
        context
    );
    assert_eq!(decode_shared_context(&compact).unwrap(), context);
    assert_eq!(decode_shared_context_lz4(&compressed).unwrap(), context);
    let json_scan = bench(|| scan_json(black_box(&json)));
    let compact_scan = bench(|| scan_compact(black_box(&compact)));
    let compressed_scan = bench(|| scan_compressed(black_box(&compressed)));
    let full_scan = bench(|| scan_full_compressed(black_box(&compressed)));
    assert_eq!(scan_json(&json), scan_compact(&compact));
    assert_eq!(scan_json(&json), scan_compressed(&compressed));
    assert_eq!(scan_json(&json), scan_full_compressed(&compressed));

    println!(
        "workload={} entries={} json_bytes={} compact_bytes={} compressed_bytes={} memory_reduction={:.2}x json_encode_us={} compact_encode_us={} encode_speedup={:.2}x compressed_encode_us={} json_decode_us={} compressed_decode_us={} decode_speedup={:.2}x compressed_decode_speedup={:.2}x json_scan_us={} compact_scan_us={} compressed_scan_us={} scan_speedup={:.2}x compressed_scan_speedup={:.2}x full_scan_us={} full_scan_speedup={:.2}x",
        if unique_values {
            "unique-values"
        } else {
            "repeated-context"
        },
        entries,
        json.len(),
        compact.len(),
        compressed.len(),
        json.len() as f64 / compressed.len() as f64,
        json_encode.as_micros(),
        compact_encode.as_micros(),
        json_encode.as_secs_f64() / compact_encode.as_secs_f64(),
        compressed_encode.as_micros(),
        json_decode.as_micros(),
        compressed_decode.as_micros(),
        json_decode.as_secs_f64() / compact_decode.as_secs_f64(),
        json_decode.as_secs_f64() / compressed_decode.as_secs_f64(),
        json_scan.as_micros(),
        compact_scan.as_micros(),
        compressed_scan.as_micros(),
        json_scan.as_secs_f64() / compact_scan.as_secs_f64(),
        json_scan.as_secs_f64() / compressed_scan.as_secs_f64(),
        full_scan.as_micros(),
        json_scan.as_secs_f64() / full_scan.as_secs_f64(),
    );
}

fn main() {
    run_workload(false);
    run_workload(true);
}

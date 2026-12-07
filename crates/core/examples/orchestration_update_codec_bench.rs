use chrono::{DateTime, Utc};
use hl_core::{
    CompactTimestamp, ContextScope, ContextUpdate, ContextUpdateJournalVisitor, ContextUpdateKind,
    OrchestrationRunId, ProjectId, WorkerId, decode_context_update_journal,
    decode_context_update_journal_lz4, encode_context_update_journal,
    encode_context_update_journal_lz4, scan_context_update_journal,
    scan_context_update_journal_lz4,
};
use std::hint::black_box;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn base_time() -> DateTime<Utc> {
    DateTime::from_timestamp(1_786_000_000, 123_456_789).unwrap()
}

fn updates(count: usize, unique_subjects: bool) -> Vec<ContextUpdate> {
    let at = base_time();
    (0..count)
        .map(|index| {
            let subject_index = if unique_subjects { index } else { index % 512 };
            ContextUpdate {
                sequence: index as u64 + 1,
                scope: if index % 32 == 0 {
                    ContextScope::Project(ProjectId::from_u128(2))
                } else {
                    ContextScope::Run(OrchestrationRunId::from_u128(1))
                },
                kind: match index % 5 {
                    0 => ContextUpdateKind::RunCreated,
                    1 => ContextUpdateKind::Brief,
                    2 => ContextUpdateKind::Entry,
                    3 => ContextUpdateKind::Handoff,
                    _ => ContextUpdateKind::Ownership,
                },
                subject: (index % 8 != 0).then(|| {
                    Arc::from(format!(
                        "orchestration/context/subject-{subject_index}: compact blackboard synchronization key"
                    ))
                }),
                worker: (index % 4 != 0)
                    .then(|| WorkerId::from_u128((index % 64) as u128 + 1)),
                updated_at: at,
            }
        })
        .collect()
}

struct Scan {
    checksum: usize,
}

impl ContextUpdateJournalVisitor for Scan {
    fn context_update(
        &mut self,
        sequence: u64,
        _scope: ContextScope,
        _kind: ContextUpdateKind,
        subject: Option<&str>,
        _worker: Option<WorkerId>,
        _updated_at: CompactTimestamp,
    ) {
        self.checksum += black_box(sequence as usize + subject.map_or(0, str::len));
    }
}

fn scan_json(bytes: &[u8]) -> usize {
    let updates: Vec<ContextUpdate> = serde_json::from_slice(bytes).unwrap();
    updates
        .iter()
        .map(|update| {
            black_box(update.sequence as usize + update.subject.as_ref().map_or(0, |s| s.len()))
        })
        .sum()
}

fn scan_compact(bytes: &[u8]) -> usize {
    let mut scan = Scan { checksum: 0 };
    scan_context_update_journal(bytes, &mut scan).unwrap();
    scan.checksum
}

fn scan_compressed(bytes: &[u8]) -> usize {
    let mut scan = Scan { checksum: 0 };
    scan_context_update_journal_lz4(bytes, &mut scan).unwrap();
    scan.checksum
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

fn run_workload(unique_subjects: bool) {
    let count = std::env::var("UPDATES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(100_000);
    let updates = updates(count, unique_subjects);
    let json = serde_json::to_vec(&updates).unwrap();
    let compact = encode_context_update_journal(&updates).unwrap();
    let compressed = encode_context_update_journal_lz4(&updates).unwrap();
    assert_eq!(decode_context_update_journal(&compact).unwrap(), updates);
    assert_eq!(
        decode_context_update_journal_lz4(&compressed).unwrap(),
        updates
    );
    let json_scan = bench(|| scan_json(black_box(&json)));
    let compact_scan = bench(|| scan_compact(black_box(&compact)));
    let compressed_scan = bench(|| scan_compressed(black_box(&compressed)));
    assert_eq!(scan_json(&json), scan_compact(&compact));
    assert_eq!(scan_json(&json), scan_compressed(&compressed));
    println!(
        "workload={} updates={} json_bytes={} compact_bytes={} compressed_bytes={} memory_reduction={:.2}x json_scan_us={} compact_scan_us={} compressed_scan_us={} scan_speedup={:.2}x compressed_scan_speedup={:.2}x",
        if unique_subjects {
            "unique-subjects"
        } else {
            "repeated-updates"
        },
        count,
        json.len(),
        compact.len(),
        compressed.len(),
        json.len() as f64 / compressed.len() as f64,
        json_scan.as_micros(),
        compact_scan.as_micros(),
        compressed_scan.as_micros(),
        json_scan.as_secs_f64() / compact_scan.as_secs_f64(),
        json_scan.as_secs_f64() / compressed_scan.as_secs_f64(),
    );
}

fn main() {
    run_workload(false);
    run_workload(true);
}

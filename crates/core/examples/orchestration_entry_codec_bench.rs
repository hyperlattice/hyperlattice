use chrono::{DateTime, Utc};
use hl_core::{
    CompactTimestamp, ContextEntry, ContextEntryJournalVisitor, WorkerId,
    decode_context_entry_journal, decode_context_entry_journal_lz4, encode_context_entry_journal,
    encode_context_entry_journal_lz4, scan_context_entry_journal, scan_context_entry_journal_lz4,
};
use std::hint::black_box;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn base_time() -> DateTime<Utc> {
    DateTime::from_timestamp(1_786_000_000, 123_456_789).unwrap()
}

fn entries(count: usize, unique_values: bool) -> Vec<ContextEntry> {
    (0..count)
        .map(|index| {
            let key_index = if unique_values { index } else { index % 512 };
            let value_index = if unique_values { index } else { index % 2048 };
            ContextEntry {
                key: Arc::from(format!("contract/decision/{key_index}")),
                value: Arc::from(format!(
                    "shared markdown context entry {value_index}: use compact fan-out, preserve disjoint ownership, and include validation evidence"
                )),
                author_worker: Some(WorkerId::from_u128((index % 64) as u128 + 1)),
                version: index as u64 + 1,
                updated_at: base_time(),
            }
        })
        .collect()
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

struct Scan {
    checksum: usize,
}
impl ContextEntryJournalVisitor for Scan {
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

fn scan_json(bytes: &[u8]) -> usize {
    let entries: Vec<ContextEntry> = serde_json::from_slice(bytes).unwrap();
    entries
        .iter()
        .map(|entry| black_box(entry.key.len() + entry.value.len() + entry.version as usize))
        .sum()
}
fn scan_compact(bytes: &[u8]) -> usize {
    let mut scan = Scan { checksum: 0 };
    scan_context_entry_journal(bytes, &mut scan).unwrap();
    scan.checksum
}
fn scan_compressed(bytes: &[u8]) -> usize {
    let mut scan = Scan { checksum: 0 };
    scan_context_entry_journal_lz4(bytes, &mut scan).unwrap();
    scan.checksum
}

fn run(unique_values: bool) {
    let count = std::env::var("ENTRIES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(100_000);
    let entries = entries(count, unique_values);
    let json = serde_json::to_vec(&entries).unwrap();
    let compact = encode_context_entry_journal(&entries).unwrap();
    let compressed = encode_context_entry_journal_lz4(&entries).unwrap();
    assert_eq!(decode_context_entry_journal(&compact).unwrap(), entries);
    assert_eq!(
        decode_context_entry_journal_lz4(&compressed).unwrap(),
        entries
    );

    let json_scan = bench(|| scan_json(black_box(&json)));
    let compact_scan = bench(|| scan_compact(black_box(&compact)));
    let compressed_scan = bench(|| scan_compressed(black_box(&compressed)));
    assert_eq!(scan_json(&json), scan_compact(&compact));
    assert_eq!(scan_json(&json), scan_compressed(&compressed));
    println!(
        "workload={} entries={} json_bytes={} compact_bytes={} compressed_bytes={} memory_reduction={:.2}x json_scan_us={} compact_scan_us={} compressed_scan_us={} scan_speedup={:.2}x compressed_scan_speedup={:.2}x",
        if unique_values {
            "unique-values"
        } else {
            "repeated-entries"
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
    run(false);
    run(true);
}

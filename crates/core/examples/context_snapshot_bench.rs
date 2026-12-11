use chrono::Utc;
use hl_core::{
    ContextEntry, HandoffRecord, OrchestrationRunId, OwnershipRecord, SharedContext,
    SharedContextSnapshot, VerificationStatus, WorkerId, WorkerLabel,
};
use std::hint::black_box;
use std::path::PathBuf;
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

fn context(entries: usize, workers: usize, files_per_handoff: usize) -> SharedContext {
    let now = Utc::now();
    SharedContext {
        run: Some(OrchestrationRunId::from_u128(1)),
        entries: (0..entries)
            .map(|index| ContextEntry {
                key: Arc::from(format!("contract/decision/{index}")),
                value: Arc::from(format!("shared markdown context entry {index}")),
                author_worker: Some(WorkerId::from_u128(index as u128 + 1)),
                version: index as u64 + 1,
                updated_at: now,
            })
            .collect(),
        ownership: (0..workers)
            .map(|index| OwnershipRecord {
                worker: WorkerId::from_u128(index as u128 + 1),
                label: WorkerLabel::new(format!("worker-{index}")),
                worktree: PathBuf::from(format!("/tmp/hyperlattice/worktrees/worker-{index}")),
                branch: Some(Arc::from(format!("worker/{index}"))),
                globs: vec![
                    Arc::from(format!("crates/core/src/worker-{index}/**")),
                    Arc::from(format!("crates/core/tests/worker-{index}/**")),
                ],
            })
            .collect(),
        handoffs: (0..workers)
            .map(|index| HandoffRecord {
                worker: WorkerId::from_u128(index as u128 + 1),
                summary: Arc::from(format!("worker {index} completed its owned slice")),
                changed_files: (0..files_per_handoff)
                    .map(|file| {
                        PathBuf::from(format!(
                            "/tmp/hyperlattice/worktrees/worker-{index}/crates/core/src/file-{file}.rs"
                        ))
                    })
                    .collect(),
                branch: Some(Arc::from(format!("worker/{index}"))),
                verification_status: VerificationStatus::Ok,
                open_questions: vec![Arc::from(format!("follow up on worker {index}"))],
                updated_at: now,
            })
            .collect(),
        ..SharedContext::default()
    }
}

fn vec_bytes<T>(values: &Vec<T>) -> usize {
    values.capacity() * std::mem::size_of::<T>()
}

fn path_bytes(path: &std::path::Path) -> usize {
    path.as_os_str().len()
}

fn deep_copy_bytes(context: &SharedContext) -> usize {
    let ownership = vec_bytes(&context.ownership)
        + context
            .ownership
            .iter()
            .map(|record| {
                path_bytes(&record.worktree)
                    + vec_bytes(&record.globs)
                    + usize::from(record.branch.is_some()) * std::mem::size_of::<Arc<str>>()
            })
            .sum::<usize>();
    let handoffs = vec_bytes(&context.handoffs)
        + context
            .handoffs
            .iter()
            .map(|record| {
                vec_bytes(&record.changed_files)
                    + record
                        .changed_files
                        .iter()
                        .map(|path| path_bytes(path))
                        .sum::<usize>()
                    + vec_bytes(&record.open_questions)
            })
            .sum::<usize>();
    std::mem::size_of::<SharedContext>() + vec_bytes(&context.entries) + ownership + handoffs
}

fn bench_speed_deep(context: &SharedContext, fanout: usize, rounds: usize) -> Duration {
    let start = Instant::now();
    for _ in 0..rounds {
        let mut copies = Vec::with_capacity(fanout);
        for _ in 0..fanout {
            copies.push(black_box(context.clone()));
        }
        black_box(&copies);
        drop(copies);
    }
    start.elapsed()
}

fn bench_speed_snapshot(
    snapshot: &SharedContextSnapshot,
    fanout: usize,
    rounds: usize,
) -> Duration {
    let start = Instant::now();
    for _ in 0..rounds {
        let mut copies = Vec::with_capacity(fanout);
        for _ in 0..fanout {
            copies.push(black_box(snapshot.clone()));
        }
        black_box(&copies);
        drop(copies);
    }
    start.elapsed()
}

fn memory_deep(context: &SharedContext, fanout: usize) -> usize {
    let before = peak_rss_bytes();
    let mut copies = Vec::with_capacity(fanout);
    for _ in 0..fanout {
        copies.push(context.clone());
    }
    black_box(&copies);
    peak_rss_bytes().saturating_sub(before)
}

fn memory_snapshot(snapshot: &SharedContextSnapshot, fanout: usize) -> usize {
    let before = peak_rss_bytes();
    let mut copies = Vec::with_capacity(fanout);
    for _ in 0..fanout {
        copies.push(snapshot.clone());
    }
    black_box(&copies);
    peak_rss_bytes().saturating_sub(before)
}

fn child_memory(mode: &str, entries: usize, workers: usize, files: usize, fanout: usize) -> usize {
    let exe = std::env::current_exe().unwrap();
    let output = Command::new(exe)
        .arg(mode)
        .arg(entries.to_string())
        .arg(workers.to_string())
        .arg(files.to_string())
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
    if args.len() == 6 {
        let entries: usize = args[2].parse().unwrap();
        let workers: usize = args[3].parse().unwrap();
        let files: usize = args[4].parse().unwrap();
        let fanout: usize = args[5].parse().unwrap();
        let context = context(entries, workers, files);
        let bytes = match args[1].as_str() {
            "memory-deep" => memory_deep(&context, fanout),
            "memory-snapshot" => memory_snapshot(&context.into_snapshot(), fanout),
            other => panic!("unknown mode {other}"),
        };
        println!("memory_delta_bytes={bytes}");
        return;
    }

    let entries = std::env::var("BENCH_ENTRIES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(256);
    let workers = std::env::var("BENCH_WORKERS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(64);
    let files = std::env::var("BENCH_FILES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(8);
    let fanout = std::env::var("BENCH_FANOUT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(1024);
    let rounds = std::env::var("BENCH_ROUNDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(16);

    let context = context(entries, workers, files);
    let deep_bytes = deep_copy_bytes(&context);
    let snapshot = context.snapshot();
    black_box((
        context.entries.len(),
        context.ownership.len(),
        context.handoffs.len(),
    ));

    let deep_time = bench_speed_deep(black_box(&context), fanout, rounds);
    let snapshot_time = bench_speed_snapshot(black_box(&snapshot), fanout, rounds);
    let deep_memory = child_memory("memory-deep", entries, workers, files, fanout);
    let snapshot_memory = child_memory("memory-snapshot", entries, workers, files, fanout);

    let arc_header = 2 * std::mem::size_of::<usize>();
    let logical_deep = fanout * deep_bytes;
    let logical_snapshot = fanout * std::mem::size_of::<SharedContextSnapshot>()
        + arc_header
        + std::mem::size_of::<SharedContext>();

    println!(
        "workload: clone/broadcast SharedContext entries={entries} workers={workers} files_per_handoff={files} fanout={fanout} rounds={rounds}"
    );
    println!(
        "type_sizes: context={} B snapshot_handle={} B deep_copy={} B",
        std::mem::size_of::<SharedContext>(),
        std::mem::size_of::<SharedContextSnapshot>(),
        deep_bytes
    );
    println!(
        "deep_clone: {:.3} ms, peak_rss_delta={} B",
        deep_time.as_secs_f64() * 1000.0,
        deep_memory
    );
    println!(
        "snapshot_arc: {:.3} ms, peak_rss_delta={} B",
        snapshot_time.as_secs_f64() * 1000.0,
        snapshot_memory
    );
    println!(
        "logical_copy_bytes: deep={} snapshot={} reduction={:.1}x",
        logical_deep,
        logical_snapshot,
        ratio(logical_deep as f64, logical_snapshot as f64)
    );
    println!(
        "speedup={:.1}x logical_memory_reduction={:.1}x peak_rss_reduction={:.1}x",
        ratio(deep_time.as_secs_f64(), snapshot_time.as_secs_f64()),
        ratio(logical_deep as f64, logical_snapshot as f64),
        ratio(deep_memory as f64, snapshot_memory as f64),
    );
}

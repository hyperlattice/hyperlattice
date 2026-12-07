use chrono::Utc;
use hl_core::{HandoffRecord, OrchestrationRunId, OwnershipRecord, VerificationStatus};
use hl_engine::context::{ContextStore, Result};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

fn measure<T>(operation: impl FnOnce() -> Result<T>) -> (Duration, T) {
    let started = Instant::now();
    let value = operation().unwrap();
    (started.elapsed(), std::hint::black_box(value))
}

fn peak_rss_bytes() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status
        .lines()
        .find(|line| line.starts_with("VmHWM:"))
        .unwrap();
    let kb: usize = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    kb * 1024
}

fn first_line(text: &str, max_chars: usize) -> String {
    let line = text.lines().next().unwrap_or_default();
    let mut output = line.chars().take(max_chars).collect::<String>();
    if line.chars().count() > max_chars {
        output.push('…');
    }
    output
}

fn truncate_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    if max_bytes <= 3 {
        let end = floor_char_boundary(text, max_bytes);
        return text[..end].to_owned();
    }
    let end = floor_char_boundary(text, max_bytes - 3);
    format!("{}...", &text[..end])
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn legacy_render_preamble(
    store: &ContextStore,
    run: hl_core::OrchestrationRunId,
    worker: Option<&str>,
    max_bytes: usize,
) -> Result<String> {
    let info = store.run(run)?.unwrap();
    let mut preamble = String::with_capacity(max_bytes.min(8192));
    preamble.push_str("# Shared orchestration context\n");
    preamble.push_str(&format!("Run: {}", info.id));
    if let Some(worker) = worker {
        preamble.push_str(&format!("Worker: {}\n", first_line(worker, 80)));
    }
    preamble.push_str(&format!("Goal: {}\n", first_line(&info.brief.goal, 240)));

    if let Some(worker) = worker {
        let ownership = store.ownership(run)?;
        if let Some(record) = ownership.iter().find(|record| record.worker == worker) {
            preamble.push_str("Owned paths:\n");
            for glob in record.globs.iter().take(16) {
                preamble.push_str(&format!("- {}\n", first_line(glob, 120)));
            }
        }
    }

    let handoffs = store.handoffs(run)?;
    if !handoffs.is_empty() {
        preamble.push_str("Recent handoffs:\n");
        for handoff in handoffs.iter().take(8) {
            preamble.push_str(&format!(
                "- {} [{}]: {}\n",
                first_line(&handoff.worker, 80),
                handoff.verification_status,
                first_line(&handoff.summary, 160)
            ));
        }
    }
    Ok(truncate_bytes(&preamble, max_bytes))
}

fn populate(db: &Path, workers: usize, payload_bytes: usize) -> OrchestrationRunId {
    let mut store = ContextStore::open(db).unwrap();
    let run = store
        .create_run(Some("bench"), Some("benchmark bounded preambles"), None)
        .unwrap();
    println!("populating {workers} workers with {payload_bytes}-byte handoffs...");
    let populate = Instant::now();
    for index in 0..workers {
        let worker = format!("worker-{index}");
        store
            .record_handoff(
                run,
                &HandoffRecord {
                    worker: worker.clone(),
                    summary: format!("summary-{index}-{}", "x".repeat(payload_bytes)),
                    changed_files: vec!["crates/engine/src/context.rs".into()],
                    branch: Some("bench".into()),
                    verification_status: VerificationStatus::Ok,
                    open_questions: Vec::new(),
                    updated_at: Utc::now(),
                },
            )
            .unwrap();
        store
            .set_ownership(
                run,
                &OwnershipRecord {
                    worker,
                    worktree_path: Some(format!("/tmp/worktree-{index}")),
                    branch: Some("bench".into()),
                    globs: vec![format!("crates/worker-{index}/**")],
                    updated_at: Utc::now(),
                },
            )
            .unwrap();
    }
    println!("populated in {:?}", populate.elapsed());
    run
}

fn measure_child(
    mode: &str,
    db: &Path,
    run: OrchestrationRunId,
    workers: usize,
    rounds: usize,
) -> (Duration, usize) {
    let store = ContextStore::open(db).unwrap();
    let target = format!("worker-{}", workers - 1);
    let mut total = Duration::ZERO;
    for _ in 0..rounds {
        let (elapsed, preamble) = measure(|| {
            if mode == "legacy" {
                legacy_render_preamble(&store, run, Some(&target), 4096)
            } else {
                store.render_preamble(run, Some(&target), 4096)
            }
        });
        assert!(preamble.len() <= 4096);
        total += elapsed;
    }
    (total, peak_rss_bytes())
}

fn run_child() -> bool {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) != Some("--child") {
        return false;
    }
    let mode = &args[2];
    let db = Path::new(&args[3]);
    let run = args[4].parse().unwrap();
    let workers = args[5].parse().unwrap();
    let rounds = args[6].parse().unwrap();
    let (elapsed, rss) = measure_child(mode, db, run, workers, rounds);
    println!("{:.6},{rss}", elapsed.as_secs_f64() * 1000.0);
    true
}

fn main() {
    if run_child() {
        return;
    }
    let workers = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(2048);
    let payload_bytes = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(16 * 1024);
    let rounds = std::env::args()
        .nth(3)
        .and_then(|value| value.parse().ok())
        .unwrap_or(32);
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("context.db");
    let run = populate(&db, workers, payload_bytes);

    let exe = std::env::current_exe().unwrap();
    let mut results = Vec::new();
    for mode in ["legacy", "optimized"] {
        let output = Command::new(&exe)
            .arg("--child")
            .arg(mode)
            .arg(&db)
            .arg(run.to_string())
            .arg(workers.to_string())
            .arg(rounds.to_string())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let line = stdout.lines().last().unwrap();
        let (elapsed, rss) = line.split_once(',').unwrap();
        results.push((
            mode,
            elapsed.parse::<f64>().unwrap(),
            rss.parse::<usize>().unwrap(),
        ));
    }
    let legacy = results[0];
    let optimized = results[1];
    println!("implementation,total_ms,avg_ms,peak_process_rss_bytes");
    for (mode, elapsed, rss) in results {
        println!("{mode},{elapsed:.3},{:.3},{rss}", elapsed / rounds as f64);
    }
    println!("speedup,{:.1}x", legacy.1 / optimized.1.max(0.000001));
    println!(
        "memory_reduction,{:.1}x",
        legacy.2 as f64 / optimized.2.max(1) as f64
    );
}

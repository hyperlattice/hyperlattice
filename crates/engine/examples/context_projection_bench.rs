use hl_core::{ContextScope, OrchestrationRunId, OwnershipRecord, WorkerId, WorkerLabel};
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

fn scope() -> ContextScope {
    ContextScope::Run(OrchestrationRunId::from_u128(424242))
}

fn populate(
    db: &Path,
    ownership_rows: usize,
    globs_per_row: usize,
    glob_bytes: usize,
    brief_items: usize,
    brief_item_bytes: usize,
) {
    println!(
        "populating {ownership_rows} ownership rows x {globs_per_row} globs x {glob_bytes} bytes..."
    );
    let populate = Instant::now();
    let mut store = ContextStore::open_database(db).unwrap();
    let item = format!("item-{}", "x".repeat(brief_item_bytes));
    let constraints = vec![item.clone(); brief_items];
    let verification = vec![item; brief_items];
    store
        .set_brief(
            scope(),
            &format!("projection benchmark {}", "goal ".repeat(1000)),
            &constraints,
            &verification,
        )
        .unwrap();
    let glob = format!("src/**/{}", "x".repeat(glob_bytes));
    for row in 0..ownership_rows {
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worker: WorkerId::from_u128(row as u128 + 1),
                    label: WorkerLabel::new(format!("worker-{row:08}")),
                    worktree: std::path::PathBuf::from("/tmp/worktree"),
                    branch: None,
                    globs: vec![glob.as_str().into(); globs_per_row],
                },
            )
            .unwrap();
    }
    println!("populated in {:?}", populate.elapsed());
}

fn push_bounded(output: &mut String, text: &str, max_bytes: usize) {
    let remaining = max_bytes.saturating_sub(output.len());
    if remaining == 0 {
        return;
    }
    if text.len() <= remaining {
        output.push_str(text);
    } else {
        let mut end = remaining;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        output.push_str(&text[..end]);
    }
}

fn legacy_render_preamble(
    store: &ContextStore,
    scope: ContextScope,
    max_bytes: usize,
) -> Result<usize> {
    let mut output = String::with_capacity(max_bytes);
    push_bounded(&mut output, "# Shared context\n", max_bytes);
    if let Some(brief) = store.brief(scope)? {
        push_bounded(&mut output, &format!("Goal: {}\n", brief.goal), max_bytes);
        if !brief.constraints.is_empty() {
            push_bounded(&mut output, "Constraints:\n", max_bytes);
            for constraint in &brief.constraints {
                push_bounded(&mut output, &format!("- {constraint}\n"), max_bytes);
            }
        }
        if !brief.verification_commands.is_empty() {
            push_bounded(&mut output, "Verification commands:\n", max_bytes);
            for command in &brief.verification_commands {
                push_bounded(&mut output, &format!("- {command}\n"), max_bytes);
            }
        }
    }
    let ownership = store.ownership(scope)?;
    if !ownership.is_empty() {
        push_bounded(&mut output, "Owned paths:\n", max_bytes);
        for record in &ownership {
            push_bounded(
                &mut output,
                &format!(
                    "- {}: {}\n",
                    record.label,
                    record
                        .globs
                        .iter()
                        .map(|glob| glob.as_ref())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                max_bytes,
            );
        }
    }
    Ok(output.len())
}

fn measure_child(mode: &str, db: &Path, rounds: usize) -> (Duration, usize) {
    let store = ContextStore::open_database(db).unwrap();
    let (elapsed, bytes) = measure(|| {
        let mut bytes = 0;
        for _ in 0..rounds {
            bytes += if mode == "legacy" {
                legacy_render_preamble(&store, scope(), 4096)?
            } else {
                store.render_preamble(scope(), 4096)?.len()
            };
        }
        Ok(bytes)
    });
    assert!(bytes > 0);
    (elapsed / rounds as u32, peak_rss_bytes())
}

fn run_child() -> bool {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) != Some("--child") {
        return false;
    }
    let mode = &args[2];
    let db = Path::new(&args[3]);
    let rounds = args[4].parse().unwrap();
    let (elapsed, rss) = measure_child(mode, db, rounds);
    println!("{:.6},{rss}", elapsed.as_secs_f64() * 1000.0);
    true
}

fn main() {
    if run_child() {
        return;
    }
    let ownership_rows = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(256);
    let globs_per_row = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(8192);
    let glob_bytes = std::env::args()
        .nth(3)
        .and_then(|value| value.parse().ok())
        .unwrap_or(256);
    let brief_items = std::env::args()
        .nth(4)
        .and_then(|value| value.parse().ok())
        .unwrap_or(2048);
    let brief_item_bytes = std::env::args()
        .nth(5)
        .and_then(|value| value.parse().ok())
        .unwrap_or(1024);
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("context.sqlite3");
    populate(
        &db,
        ownership_rows,
        globs_per_row,
        glob_bytes,
        brief_items,
        brief_item_bytes,
    );

    let exe = std::env::current_exe().unwrap();
    let mut results = Vec::new();
    for (mode, rounds) in [("legacy", 2usize), ("optimized", 64usize)] {
        let output = Command::new(&exe)
            .arg("--child")
            .arg(mode)
            .arg(&db)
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
    println!("implementation,per_render_ms,peak_process_rss_bytes");
    for (mode, elapsed, rss) in results {
        println!("{mode},{elapsed:.3},{rss}");
    }
    println!("speedup,{:.1}x", legacy.1 / optimized.1.max(0.000001));
    println!(
        "memory_reduction,{:.1}x",
        legacy.2 as f64 / optimized.2.max(1) as f64
    );
}

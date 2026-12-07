use hl_core::OrchestrationRunId;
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

fn legacy_brief_preamble(
    store: &ContextStore,
    run: OrchestrationRunId,
    max_bytes: usize,
) -> Result<String> {
    let info = store.run(run)?.unwrap();
    let mut preamble = String::with_capacity(max_bytes.min(8192));
    preamble.push_str("# Shared orchestration context\n");
    preamble.push_str(&format!("Run: {}", info.id));
    if !info.name.is_empty() {
        preamble.push_str(&format!(" ({})", info.name));
    }
    preamble.push('\n');
    if !info.brief.goal.is_empty() {
        preamble.push_str(&format!("Goal: {}\n", first_line(&info.brief.goal, 240)));
    }
    if !info.brief.constraints.is_empty() {
        preamble.push_str(&format!(
            "Constraints: {}\n",
            first_line(&info.brief.constraints, 240)
        ));
    }
    if !info.brief.verification_commands.is_empty() {
        preamble.push_str("Verification:\n");
        for command in info.brief.verification_commands.iter().take(8) {
            preamble.push_str(&format!("- {}\n", first_line(command, 160)));
        }
    }
    if preamble.len() > max_bytes {
        preamble.truncate(max_bytes);
    }
    Ok(preamble)
}

fn first_line(text: &str, max_chars: usize) -> String {
    let line = text.lines().next().unwrap_or_default();
    let mut output = String::new();
    let mut chars = line.chars();
    for _ in 0..max_chars {
        let Some(character) = chars.next() else {
            return output;
        };
        output.push(character);
    }
    if chars.next().is_some() {
        output.push('…');
    }
    output
}

fn populate(
    db: &Path,
    field_mebibytes: usize,
    commands: usize,
    command_bytes: usize,
) -> OrchestrationRunId {
    let mut store = ContextStore::open(db).unwrap();
    let run = store.create_run(Some("brief-bench"), None, None).unwrap();
    println!(
        "populating two {field_mebibytes} MiB brief fields and {commands} commands of {command_bytes} bytes..."
    );
    let populate = Instant::now();
    let goal = format!("goal-{}", "g".repeat(field_mebibytes * 1024 * 1024));
    let constraints = format!("constraints-{}", "c".repeat(field_mebibytes * 1024 * 1024));
    let commands: Vec<String> = (0..commands)
        .map(|index| format!("command-{index}-{}", "x".repeat(command_bytes)))
        .collect();
    store
        .update_brief(
            run,
            Some(&goal),
            Some(&constraints),
            Some(commands.as_slice()),
        )
        .unwrap();
    println!("populated in {:?}", populate.elapsed());
    run
}

fn measure_child(
    mode: &str,
    db: &Path,
    run: OrchestrationRunId,
    rounds: usize,
) -> (Duration, usize) {
    let store = ContextStore::open(db).unwrap();
    let mut total = Duration::ZERO;
    let mut expected = None;
    for _ in 0..rounds {
        let (elapsed, preamble) = measure(|| {
            if mode == "legacy" {
                legacy_brief_preamble(&store, run, 4096)
            } else {
                store.render_preamble(run, None, 4096)
            }
        });
        assert!(preamble.len() <= 4096);
        assert!(preamble.contains("Verification:"));
        if let Some(expected) = &expected {
            assert_eq!(&preamble, expected);
        } else {
            expected = Some(preamble);
        }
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
    let rounds = args[5].parse().unwrap();
    let (elapsed, rss) = measure_child(mode, db, run, rounds);
    println!("{:.6},{rss}", elapsed.as_secs_f64() * 1000.0);
    true
}

fn main() {
    if run_child() {
        return;
    }
    let field_mebibytes = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(256);
    let commands = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(2048);
    let command_bytes = std::env::args()
        .nth(3)
        .and_then(|value| value.parse().ok())
        .unwrap_or(16384);
    let rounds = std::env::args()
        .nth(4)
        .and_then(|value| value.parse().ok())
        .unwrap_or(4);
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("context.db");
    let run = populate(&db, field_mebibytes, commands, command_bytes);

    let exe = std::env::current_exe().unwrap();
    let mut results = Vec::new();
    for mode in ["legacy", "optimized"] {
        let output = Command::new(&exe)
            .arg("--child")
            .arg(mode)
            .arg(&db)
            .arg(run.to_string())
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

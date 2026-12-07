use hl_core::{ContextScope, OrchestrationRunId};
use hl_engine::context::{ContextError, ContextStore, Result};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

#[derive(serde::Deserialize)]
struct ImportEntry {
    key: String,
    value: String,
}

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

fn write_input(path: &Path, entries: usize, value_bytes: usize) {
    let file = std::fs::File::create(path).unwrap();
    let mut file = BufWriter::new(file);
    let value = "x".repeat(value_bytes);
    for index in 0..entries {
        writeln!(file, "{{\"key\":\"key-{index:08}\",\"value\":\"{value}\"}}").unwrap();
    }
    file.flush().unwrap();
}

fn parse_line(line: std::io::Result<String>, index: usize) -> Result<(String, String)> {
    let line = line.map_err(|error| {
        ContextError::InvalidInput(format!("cannot read import line {}: {error}", index + 1))
    })?;
    let entry: ImportEntry = serde_json::from_str(&line).map_err(|error| {
        ContextError::InvalidInput(format!("invalid import line {}: {error}", index + 1))
    })?;
    Ok((entry.key, entry.value))
}

fn measure_child(mode: &str, dir: &Path, entries: usize) -> (Duration, usize) {
    let input = dir.join("entries.ndjson");
    let db = dir.join(format!("{mode}.sqlite3"));
    let mut store = ContextStore::open_database(&db).unwrap();
    let (elapsed, count) = measure(|| match mode {
        "individual" => {
            let mut count = 0;
            for (index, line) in BufReader::new(std::fs::File::open(input)?)
                .lines()
                .enumerate()
            {
                let (key, value) = parse_line(line, index)?;
                store.set_entry(scope(), &key, &value, None)?;
                count += 1;
            }
            Ok(count)
        }
        "buffered" => {
            let input = std::fs::read_to_string(input)?;
            let entries = input
                .lines()
                .enumerate()
                .map(|(index, line)| {
                    let entry: ImportEntry = serde_json::from_str(line).map_err(|error| {
                        ContextError::InvalidInput(format!(
                            "invalid import line {}: {error}",
                            index + 1
                        ))
                    })?;
                    Ok((entry.key, entry.value))
                })
                .collect::<Result<Vec<_>>>()?;
            store.set_entries(scope(), entries, None)
        }
        "optimized" => {
            let entries = BufReader::new(std::fs::File::open(input)?)
                .lines()
                .enumerate()
                .map(|(index, line)| parse_line(line, index));
            store.try_set_entries(scope(), entries, None)
        }
        _ => unreachable!(),
    });
    assert_eq!(count, entries);
    (elapsed, peak_rss_bytes())
}

fn run_child() -> bool {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) != Some("--child") {
        return false;
    }
    let mode = &args[2];
    let dir = Path::new(&args[3]);
    let entries = args[4].parse().unwrap();
    let (elapsed, rss) = measure_child(mode, dir, entries);
    println!("{:.6},{rss}", elapsed.as_secs_f64() * 1000.0);
    true
}

fn run_phase(
    exe: &Path,
    label: &str,
    modes: &[&str],
    entries: usize,
    value_bytes: usize,
) -> Vec<(String, f64, usize)> {
    let dir = tempfile::tempdir().unwrap();
    write_input(&dir.path().join("entries.ndjson"), entries, value_bytes);
    let mut results = Vec::new();
    for mode in modes {
        let output = Command::new(exe)
            .arg("--child")
            .arg(mode)
            .arg(dir.path())
            .arg(entries.to_string())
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
            mode.to_string(),
            elapsed.parse::<f64>().unwrap(),
            rss.parse::<usize>().unwrap(),
        ));
    }
    println!("{label},entries,{entries},value_bytes,{value_bytes}");
    println!("implementation,total_ms,peak_process_rss_bytes");
    for (mode, elapsed, rss) in &results {
        println!("{mode},{elapsed:.3},{rss}");
    }
    results
}

fn main() {
    if run_child() {
        return;
    }
    let speed_entries = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(50_000);
    let memory_entries = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(2_048);
    let memory_value_bytes = std::env::args()
        .nth(3)
        .and_then(|value| value.parse().ok())
        .unwrap_or(256 * 1024);
    let exe = std::env::current_exe().unwrap();
    let speed = run_phase(
        &exe,
        "transaction_speed_workload",
        &["individual", "optimized"],
        speed_entries,
        32,
    );
    let memory = run_phase(
        &exe,
        "input_memory_workload",
        &["buffered", "optimized"],
        memory_entries,
        memory_value_bytes,
    );
    println!(
        "transaction_speedup,{:.1}x",
        speed[0].1 / speed[1].1.max(0.000001)
    );
    println!(
        "input_memory_reduction,{:.1}x",
        memory[0].2 as f64 / memory[1].2.max(1) as f64
    );
}

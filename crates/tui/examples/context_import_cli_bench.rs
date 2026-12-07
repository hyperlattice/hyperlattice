use serde_json::Value;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const RUN: &str = "00000000-0000-0000-0000-000000000042";
const WORKER: &str = "00000000-0000-0000-0000-000000000043";

fn write_input(path: &Path, entries: usize) {
    let file = std::fs::File::create(path).unwrap();
    let mut file = BufWriter::new(file);
    for index in 0..entries {
        writeln!(
            file,
            "{{\"key\":\"key-{index:08}\",\"value\":\"value-{index}\"}}"
        )
        .unwrap();
    }
    file.flush().unwrap();
}

fn hyperlattice_bin() -> PathBuf {
    if let Some(path) = option_env!("CARGO_BIN_EXE_hyperlattice") {
        return PathBuf::from(path);
    }
    std::env::current_exe()
        .unwrap()
        .parent()
        .and_then(Path::parent)
        .unwrap()
        .join("hyperlattice")
}

fn command(bin: &Path, dir: &Path) -> Command {
    let mut command = Command::new(bin);
    command
        .arg("--config-dir")
        .arg(dir.join("config"))
        .arg("--data-dir")
        .arg(dir.join("data"))
        .env("HYPERLATTICE_WORKER_LABEL", "bench")
        .env("HYPERLATTICE_WORKER_ID", WORKER)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    command
}

fn measure(operation: impl FnOnce()) -> Duration {
    let started = Instant::now();
    operation();
    started.elapsed()
}

fn legacy(dir: &Path, input: &Path) -> Duration {
    let bin = hyperlattice_bin();
    measure(|| {
        for line in BufReader::new(std::fs::File::open(input).unwrap()).lines() {
            let line = line.unwrap();
            let entry: Value = serde_json::from_str(&line).unwrap();
            let output = command(&bin, dir)
                .arg("context")
                .arg("set")
                .arg(entry["key"].as_str().unwrap())
                .arg(entry["value"].as_str().unwrap())
                .arg("--run")
                .arg(RUN)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    })
}

fn optimized(dir: &Path, input: &Path) -> Duration {
    let bin = hyperlattice_bin();
    measure(|| {
        let output = command(&bin, dir)
            .arg("context")
            .arg("import")
            .arg("--run")
            .arg(RUN)
            .arg("--file")
            .arg(input)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    })
}

fn main() {
    let entries = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(1024);
    let input_dir = tempfile::tempdir().unwrap();
    let input = input_dir.path().join("entries.ndjson");
    write_input(&input, entries);
    let bin = hyperlattice_bin();
    assert!(
        bin.exists(),
        "build the hyperlattice binary before running this benchmark"
    );

    let legacy_dir = tempfile::tempdir().unwrap();
    let optimized_dir = tempfile::tempdir().unwrap();
    let legacy = legacy(legacy_dir.path(), &input);
    let optimized = optimized(optimized_dir.path(), &input);
    println!("implementation,entries,total_ms");
    println!(
        "process_per_entry,{entries},{:.3}",
        legacy.as_secs_f64() * 1000.0
    );
    println!(
        "streamed_import,{entries},{:.3}",
        optimized.as_secs_f64() * 1000.0
    );
    println!(
        "speedup,{:.1}x",
        legacy.as_secs_f64() / optimized.as_secs_f64().max(0.000001)
    );
}

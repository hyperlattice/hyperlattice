use std::path::Path;
use std::process::{Command, Output};

fn stats(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("fake")
        .arg("--config-dir")
        .arg(dir.join("config"))
        .arg("--data-dir")
        .arg(dir.join("data"))
        .arg("stats")
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn stats_json_summarizes_cross_session_activity() {
    let dir = tempfile::tempdir().unwrap();
    let output = stats(dir.path(), &["--json"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let row: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(row["total"], 17);
    assert!(row["archived"].is_u64());
    assert!(row["accounts"].as_u64().unwrap() >= 3);
    assert!(row["projects"].as_u64().unwrap() >= 3);
    assert!(row["last_24h"].as_u64().unwrap() > 0);
    assert!(row["latest_updated_at"].is_string());
    assert!(row["by_provider"]["codex"].as_u64().unwrap() > 0);
    assert!(row["by_provider"]["claude"].as_u64().unwrap() > 0);
    assert!(row["by_project"].as_array().unwrap().iter().any(|project| {
        project["name"] == "hyperlattice" && project["sessions"].as_u64().unwrap() > 0
    }));
}

#[test]
fn stats_human_output_is_compact_and_copyable() {
    let dir = tempfile::tempdir().unwrap();
    let output = stats(dir.path(), &["--account", "codex"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("sessions\ttotal=8"), "{stdout}");
    assert!(stdout.contains("activity\tlast_24h="), "{stdout}");
    assert!(stdout.contains("provider\tcodex\t8"), "{stdout}");
    assert!(!stdout.contains("provider\tclaude"), "{stdout}");
}

#[test]
fn stats_rejects_unknown_selectors() {
    let dir = tempfile::tempdir().unwrap();
    for (flag, value) in [("--account", "missing"), ("--project", "missing")] {
        let output = stats(dir.path(), &[flag, value]);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
    }
}

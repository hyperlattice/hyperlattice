use std::path::Path;
use std::process::{Command, Output};

fn models(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("fake")
        .arg("--config-dir")
        .arg(dir.join("config"))
        .arg("--data-dir")
        .arg(dir.join("data"))
        .arg("models")
        .args(args)
        .output()
        .unwrap()
}

fn rows(output: &Output) -> Vec<serde_json::Value> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn models_json_reports_account_models_and_efforts() {
    let dir = tempfile::tempdir().unwrap();
    let output = models(dir.path(), &["--json"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows = rows(&output);
    assert_eq!(rows.len(), 4);
    let codex = rows
        .iter()
        .find(|row| row["account"] == "codex-work")
        .unwrap();
    assert_eq!(codex["provider"], "codex");
    assert!(
        codex["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|model| model["id"] == "codex-large")
    );
    let large = codex["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|model| model["id"] == "codex-large")
        .unwrap();
    assert_eq!(
        large["efforts"],
        serde_json::json!(["low", "medium", "high"])
    );
    let small = codex["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|model| model["id"] == "codex-small")
        .unwrap();
    assert_eq!(small["efforts"], serde_json::json!(["low", "medium"]));
}

#[test]
fn models_account_filter_accepts_provider_names() {
    let dir = tempfile::tempdir().unwrap();
    let output = models(dir.path(), &["--json", "--account", "codex"]);
    assert!(output.status.success());
    let rows = rows(&output);
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row["provider"] == "codex"));
}

#[test]
fn models_human_output_is_tab_separated() {
    let dir = tempfile::tempdir().unwrap();
    let output = models(dir.path(), &[]);
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("codex-work\tcodex\tcodex-large\tcodex-large\tlow,medium,high"));
    assert!(stdout.lines().all(|line| line.split('\t').count() == 5));
}

#[test]
fn models_rejects_an_unknown_account() {
    let dir = tempfile::tempdir().unwrap();
    let output = models(dir.path(), &["--account", "missing"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("no account matches missing"), "{stderr}");
}

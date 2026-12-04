use std::path::Path;
use std::process::{Command, Output};

fn projects(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("fake")
        .arg("--config-dir")
        .arg(dir.join("config"))
        .arg("--data-dir")
        .arg(dir.join("data"))
        .arg("projects")
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn projects_json_reports_names_roots_and_counts() {
    let dir = tempfile::tempdir().unwrap();
    let output = projects(dir.path(), &["--json"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<serde_json::Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 3, "{stdout}");
    assert_eq!(rows[0]["name"], "api");
    assert_eq!(rows[0]["project"], "00000000-0000-0000-0000-0000000000b1");
    assert_eq!(rows[0]["sessions"], 3);
    assert_eq!(rows[0]["active_sessions"], 3);
    assert_eq!(rows[0]["archived_sessions"], 0);
    assert!(rows.iter().all(|row| row["root"].is_string()));
}

#[test]
fn projects_human_output_is_tab_separated() {
    let dir = tempfile::tempdir().unwrap();
    let output = projects(dir.path(), &[]);
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<&str> = stdout.lines().collect();
    assert_eq!(rows.len(), 3, "{stdout}");
    assert!(rows[0].starts_with("00000000-0000-0000-0000-0000000000b1\tapi\t"));
    assert!(rows.iter().all(|row| row.split('\t').count() == 4));
}

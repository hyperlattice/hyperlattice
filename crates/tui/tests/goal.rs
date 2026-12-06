use std::path::Path;
use std::process::{Command, Output};

fn hyperlattice(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .current_dir(dir)
        .arg("--engine")
        .arg("fake")
        .arg("--config-dir")
        .arg(dir.join("config"))
        .arg("--data-dir")
        .arg(dir.join("data"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn sets_pauses_and_clears_session_goals() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = hyperlattice(dir.path(), &["sessions", "--json", "--limit", "1"]);
    let row: serde_json::Value = serde_json::from_slice(&sessions.stdout).unwrap();
    let session = row["session"].as_str().unwrap();

    let output = hyperlattice(dir.path(), &["goal", session, "finish the release"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("active goal"), "{stdout}");
    assert!(stdout.contains("finish the release"), "{stdout}");

    let output = hyperlattice(dir.path(), &["goal", session, "finish later", "--paused"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&output.stdout).contains("paused goal"));

    let output = hyperlattice(dir.path(), &["goal", session, "--clear"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&output.stdout).contains("Cleared goal"));
    assert_eq!(
        hyperlattice(dir.path(), &["goal", session]).status.code(),
        Some(1)
    );
}

#[test]
fn goal_accepts_last_for_the_newest_session() {
    let dir = tempfile::tempdir().unwrap();
    let output = hyperlattice(dir.path(), &["goal", "@last", "finish current work"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&output.stdout).contains("finish current work"));
}

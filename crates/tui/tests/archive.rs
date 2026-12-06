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
fn archive_and_unarchive_sessions_from_the_cli() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = hyperlattice(dir.path(), &["sessions", "--json", "--limit", "1"]);
    assert_eq!(sessions.status.code(), Some(0));
    let row: serde_json::Value = serde_json::from_slice(&sessions.stdout).unwrap();
    let session = row["session"].as_str().unwrap();

    let output = hyperlattice(dir.path(), &["archive", session]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Archived"), "{stdout}");
    assert!(stdout.contains(session), "{stdout}");

    let output = hyperlattice(dir.path(), &["unarchive", session]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Unarchived"), "{stdout}");

    let missing = hyperlattice(
        dir.path(),
        &["archive", "00000000-0000-0000-0000-000000000000"],
    );
    assert_eq!(missing.status.code(), Some(1));
}

#[test]
fn archive_accepts_last_for_the_newest_session() {
    let dir = tempfile::tempdir().unwrap();
    let output = hyperlattice(dir.path(), &["archive", "@last"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("Archived"));
}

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
fn compacts_sessions_from_the_cli() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = hyperlattice(dir.path(), &["sessions", "--json", "--limit", "1"]);
    let row: serde_json::Value = serde_json::from_slice(&sessions.stdout).unwrap();
    let session = row["session"].as_str().unwrap();
    let output = hyperlattice(dir.path(), &["compact", session, "auth decisions"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Compacted"), "{stdout}");
    assert!(stdout.contains(session), "{stdout}");
    assert_eq!(
        hyperlattice(
            dir.path(),
            &["compact", "00000000-0000-0000-0000-000000000000"]
        )
        .status
        .code(),
        Some(1)
    );
}

#[test]
fn compact_accepts_last_for_the_newest_session() {
    let dir = tempfile::tempdir().unwrap();
    let output = hyperlattice(dir.path(), &["compact", "@last"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&output.stdout).contains("Compacted"));
}

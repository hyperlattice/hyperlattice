use std::path::Path;
use std::process::Output;

fn hyperlattice(dir: &Path, args: &[&str]) -> Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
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
fn delete_removes_explicit_and_last_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = hyperlattice(dir.path(), &["sessions", "--json", "--limit", "1"]);
    let row: serde_json::Value = serde_json::from_slice(&sessions.stdout).unwrap();
    let session = row["session"].as_str().unwrap();

    let output = hyperlattice(dir.path(), &["delete", session]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Deleted"), "{stdout}");
    assert!(stdout.contains(session), "{stdout}");

    let output = hyperlattice(dir.path(), &["delete", "@last"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Deleted"), "{stdout}");
}

#[test]
fn delete_rejects_unknown_and_invalid_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let output = hyperlattice(
        dir.path(),
        &["delete", "00000000-0000-0000-0000-00000000dead"],
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("no session matches"), "{stderr}");

    let output = hyperlattice(dir.path(), &["delete", "not-a-session"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("invalid session id"), "{stderr}");
}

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
fn fork_accepts_explicit_last_and_turn_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = hyperlattice(dir.path(), &["sessions", "--json", "--limit", "1"]);
    let row: serde_json::Value = serde_json::from_slice(&sessions.stdout).unwrap();
    let session = row["session"].as_str().unwrap();
    for args in [
        vec!["fork", session],
        vec!["fork", "@last", "--at-turn", "0"],
    ] {
        let output = hyperlattice(dir.path(), &args);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(stdout.contains("Forked"), "{stdout}");
    }
}

#[test]
fn fork_rejects_unknown_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let output = hyperlattice(
        dir.path(),
        &["fork", "00000000-0000-0000-0000-00000000dead"],
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("no session matches"), "{stderr}");
}

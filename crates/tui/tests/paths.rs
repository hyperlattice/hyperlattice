use std::process::Command;

#[test]
fn home_flag_ignores_invalid_home_environment_fallback() {
    let home = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .args(["--home"])
        .arg(home.path())
        .args(["login", "unknown-provider"])
        .env("HYPERLATTICE_HOME", "relative")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("HYPERLATTICE_HOME must be an absolute path"),
        "{stderr}"
    );
}

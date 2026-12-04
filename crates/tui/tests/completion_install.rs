use std::process::Command;

#[test]
fn zsh_completion_installs_and_updates_idempotently() {
    let home = tempfile::tempdir().unwrap();
    let xdg = home.path().join("xdg");
    let zshrc = home.path().join(".zshrc");
    std::fs::write(&zshrc, "export HYPERLATTICE_TEST=1\n").unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
            .args(["completion", "zsh", "--install"])
            .env("HOME", home.path())
            .env("XDG_DATA_HOME", &xdg)
            .output()
            .unwrap()
    };
    let first = run();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let after_first = std::fs::read_to_string(&zshrc).unwrap();
    assert!(after_first.starts_with("export HYPERLATTICE_TEST=1\n"));
    assert!(after_first.contains("# >>> Hyperlattice completions >>>"));
    assert!(after_first.contains("site-functions/_hyperlattice"));
    assert!(xdg.join("zsh/site-functions/_hyperlattice").is_file());

    let second = run();
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert_eq!(std::fs::read_to_string(&zshrc).unwrap(), after_first);
    assert!(!home.path().join(".zshrc.backup.1").exists());
}

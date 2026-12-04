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

#[cfg(unix)]
#[test]
fn zsh_install_preserves_profile_symlinks_and_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let xdg = home.path().join("xdg");
    let real = home.path().join("real-zshrc");
    std::fs::write(&real, "# custom\n").unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::os::unix::fs::symlink(&real, home.path().join(".zshrc")).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .args(["completion", "zsh", "--install"])
        .env("HOME", home.path())
        .env("XDG_DATA_HOME", &xdg)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(home.path().join(".zshrc").is_symlink());
    assert_eq!(
        std::fs::metadata(&real).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(
        std::fs::read_to_string(&real)
            .unwrap()
            .contains("Hyperlattice completions")
    );
}

#[cfg(unix)]
#[test]
fn zsh_install_writes_through_dangling_profile_symlinks() {
    let home = tempfile::tempdir().unwrap();
    let xdg = home.path().join("xdg");
    let real = home.path().join("real-zshrc");
    std::os::unix::fs::symlink(&real, home.path().join(".zshrc")).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .args(["completion", "zsh", "--install"])
        .env("HOME", home.path())
        .env("XDG_DATA_HOME", &xdg)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(home.path().join(".zshrc").is_symlink());
    assert!(
        std::fs::read_to_string(&real)
            .unwrap()
            .contains("Hyperlattice completions")
    );
}

#[test]
fn zsh_install_rejects_non_utf8_profiles_without_replacing_them() {
    let home = tempfile::tempdir().unwrap();
    let xdg = home.path().join("xdg");
    let zshrc = home.path().join(".zshrc");
    let original = [0xff, b'#', b'\n'];
    std::fs::write(&zshrc, original).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .args(["completion", "zsh", "--install"])
        .env("HOME", home.path())
        .env("XDG_DATA_HOME", &xdg)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(std::fs::read(&zshrc).unwrap(), original);
    assert!(!home.path().join(".zshrc.backup").exists());
}

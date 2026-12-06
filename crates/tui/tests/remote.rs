use std::path::Path;
use std::process::{Command, Output};

fn remote(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .current_dir(dir)
        .arg("--config-dir")
        .arg(dir.join("config"))
        .arg("--data-dir")
        .arg(dir.join("data"))
        .arg("remote")
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn add_list_and_remove_remotes() {
    let dir = tempfile::tempdir().unwrap();
    let add = remote(
        dir.path(),
        &[
            "add",
            "builder",
            "example.com",
            "--user",
            "ubuntu",
            "--port",
            "2222",
            "--path",
            "work/project",
            "--jump",
            "ops@bastion.example.com",
            "--keepalive",
            "30",
            "--control-persist",
            "60",
        ],
    );
    assert_eq!(add.status.code(), Some(0));
    let list = remote(dir.path(), &["list", "--json"]);
    assert_eq!(list.status.code(), Some(0));
    let row: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(row["name"], "builder");
    assert_eq!(row["destination"], "ubuntu@example.com");
    assert_eq!(row["port"], 2222);
    assert_eq!(row["jump"], "ops@bastion.example.com");
    assert_eq!(row["keepalive"], 30);
    assert_eq!(row["control_persist"], 60);
    assert_eq!(
        remote(dir.path(), &["remove", "builder"]).status.code(),
        Some(0)
    );
    assert_eq!(
        remote(dir.path(), &["remove", "builder"]).status.code(),
        Some(1)
    );
}

#[test]
fn sync_and_run_use_ssh_and_rsync_with_the_configured_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.path().join("log");
    for tool in ["ssh", "rsync"] {
        std::fs::write(
            bin.join(tool),
            format!("#!/bin/sh\necho {tool} \"$@\" >> {}\n", log.display()),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(bin.join(tool), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
    }
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let exclude_file = dir.path().join("rsync-excludes");
    std::fs::write(&exclude_file, "target\n").unwrap();
    assert_eq!(
        remote(
            dir.path(),
            &["add", "builder", "example.com", "--path", "cloud/project"]
        )
        .status
        .code(),
        Some(0)
    );
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut sync_cmd = Command::new(env!("CARGO_BIN_EXE_hyperlattice"));
    let output = sync_cmd
        .current_dir(dir.path())
        .env(
            "PATH",
            format!("{}:{}", bin.display(), path.to_string_lossy()),
        )
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .args(["remote", "sync", "builder", "--local"])
        .arg(&workspace)
        .args(["--exclude", ".git/", "--exclude", "*.log"])
        .arg("--exclude-from")
        .arg(&exclude_file)
        .args(["--dry-run"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut run_cmd = Command::new(env!("CARGO_BIN_EXE_hyperlattice"));
    let output = run_cmd
        .current_dir(dir.path())
        .env(
            "PATH",
            format!("{}:{}", bin.display(), path.to_string_lossy()),
        )
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .args([
            "remote",
            "run",
            "builder",
            "--env",
            "CARGO_TERM_COLOR=always",
            "--env",
            "GREETING=it's here",
            "--download",
            "--",
            "cargo",
            "test",
            "--workspace",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));

    let download = workspace.with_file_name("downloaded-workspace");
    let mut download_cmd = Command::new(env!("CARGO_BIN_EXE_hyperlattice"));
    let output = download_cmd
        .current_dir(dir.path())
        .env(
            "PATH",
            format!("{}:{}", bin.display(), path.to_string_lossy()),
        )
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .args(["remote", "sync", "builder", "--local"])
        .arg(&download)
        .args(["--download", "--dry-run"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let sync_log = std::fs::read_to_string(&log).unwrap();
    assert!(sync_log.contains("mkdir -p 'cloud/project'"), "{sync_log}");
    assert!(sync_log.contains("rsync -az"), "{sync_log}");
    assert!(sync_log.contains("--exclude .git/"), "{sync_log}");
    assert!(sync_log.contains("--exclude *.log"), "{sync_log}");
    assert!(
        sync_log.contains(&format!("--exclude-from={}", exclude_file.display())),
        "{sync_log}"
    );
    assert!(sync_log.contains("--dry-run"), "{sync_log}");
    assert!(sync_log.contains("--itemize-changes"), "{sync_log}");
    assert!(
        sync_log.contains("example.com:'cloud/project'/"),
        "{sync_log}"
    );
    assert!(
        sync_log.contains(&format!("{}/", download.display())),
        "{sync_log}"
    );
    let run_download = format!("example.com:'cloud/project'/ {}/", dir.path().display());
    assert!(sync_log.contains(&run_download), "{sync_log}");
    assert!(
        sync_log.contains(
            r#"cd 'cloud/project' && CARGO_TERM_COLOR='always' GREETING='it'\''s here' 'cargo' 'test' '--workspace'"#
        ),
        "{sync_log}"
    );

    let mut shell_cmd = Command::new(env!("CARGO_BIN_EXE_hyperlattice"));
    let output = shell_cmd
        .current_dir(dir.path())
        .env(
            "PATH",
            format!("{}:{}", bin.display(), path.to_string_lossy()),
        )
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .args(["remote", "shell", "builder"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));

    let mut doctor_cmd = Command::new(env!("CARGO_BIN_EXE_hyperlattice"));
    let output = doctor_cmd
        .current_dir(dir.path())
        .env(
            "PATH",
            format!("{}:{}", bin.display(), path.to_string_lossy()),
        )
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .args(["remote", "doctor", "builder", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["local_ssh"], true);
    assert_eq!(report["local_rsync"], true);
    assert_eq!(report["connect"], true);
    assert_eq!(report["workspace"], true);
    assert_eq!(report["remote_rsync"], true);
    assert_eq!(report["remote_hyperlattice"], true);

    let access_log = std::fs::read_to_string(&log).unwrap();
    assert!(
        access_log.contains("cd 'cloud/project' && exec ${SHELL:-/bin/sh} -l"),
        "{access_log}"
    );
}

#[test]
fn push_and_pull_transfer_workspace_paths_with_rsync() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.path().join("transfer-log");
    for tool in ["ssh", "rsync"] {
        std::fs::write(
            bin.join(tool),
            format!("#!/bin/sh\necho {tool} \"$@\" >> {}\n", log.display()),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(bin.join(tool), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
    }
    assert_eq!(
        remote(
            dir.path(),
            &["add", "builder", "example.com", "--path", "cloud/project"]
        )
        .status
        .code(),
        Some(0)
    );
    let local = dir.path().join("artifact.txt");
    std::fs::write(&local, "artifact").unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    for args in [
        vec![
            "push",
            "builder",
            local.to_str().unwrap(),
            "artifacts/artifact.txt",
        ],
        vec![
            "pull",
            "builder",
            "artifacts/artifact.txt",
            dir.path().join("downloaded.txt").to_str().unwrap(),
        ],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
            .current_dir(dir.path())
            .env(
                "PATH",
                format!("{}:{}", bin.display(), path.to_string_lossy()),
            )
            .arg("--config-dir")
            .arg(dir.path().join("config"))
            .arg("--data-dir")
            .arg(dir.path().join("data"))
            .arg("remote")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let transfer_log = std::fs::read_to_string(&log).unwrap();
    assert!(
        transfer_log.contains("mkdir -p \"$(dirname 'cloud/project'/'artifacts/artifact.txt')\""),
        "{transfer_log}"
    );
    assert!(
        transfer_log.contains("example.com:'cloud/project'/'artifacts/artifact.txt'"),
        "{transfer_log}"
    );
    assert!(
        transfer_log.contains("example.com:'cloud/project'/'artifacts/artifact.txt'"),
        "{transfer_log}"
    );
}

#[test]
fn tunnel_passes_local_and_reverse_forwarding_to_ssh() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.path().join("tunnel-log");
    std::fs::write(
        bin.join("ssh"),
        format!("#!/bin/sh\necho ssh \"$@\" >> {}\n", log.display()),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(
        remote(dir.path(), &["add", "builder", "example.com"])
            .status
            .code(),
        Some(0)
    );
    let path = std::env::var_os("PATH").unwrap_or_default();
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .current_dir(dir.path())
        .env(
            "PATH",
            format!("{}:{}", bin.display(), path.to_string_lossy()),
        )
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .args([
            "remote",
            "tunnel",
            "builder",
            "--local",
            "3000:localhost:3000",
            "--remote",
            "8080:localhost:3000",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let tunnel_log = std::fs::read_to_string(&log).unwrap();
    assert!(tunnel_log.contains("-N"), "{tunnel_log}");
    assert!(
        tunnel_log.contains("-L 3000:localhost:3000"),
        "{tunnel_log}"
    );
    assert!(
        tunnel_log.contains("-R 8080:localhost:3000"),
        "{tunnel_log}"
    );

    let output = remote(dir.path(), &["tunnel", "builder"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("forwarding rule"), "{stderr}");
}

#[test]
fn bootstrap_checks_the_remote_platform_and_installs_the_executable() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.path().join("bootstrap-log");
    let capture = dir.path().join("setup-capture");
    let ssh_script = format!(
        "#!/bin/sh\necho ssh \"$@\" >> {}\ncase \"$*\" in\n  *\"uname -s && uname -m\"*) uname -s; uname -m ;;\n  *\"sh -s\"*) cat > {} ;;\nesac\n",
        log.display(),
        capture.display()
    );
    std::fs::write(bin.join("ssh"), ssh_script).unwrap();
    std::fs::write(
        bin.join("rsync"),
        format!("#!/bin/sh\necho rsync \"$@\" >> {}\n", log.display()),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for tool in ["ssh", "rsync"] {
            std::fs::set_permissions(bin.join(tool), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
    }
    assert_eq!(
        remote(
            dir.path(),
            &["add", "builder", "example.com", "--path", "cloud/project"]
        )
        .status
        .code(),
        Some(0)
    );
    let setup = dir.path().join("setup.sh");
    std::fs::write(&setup, "echo setup-complete\n").unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .current_dir(dir.path())
        .env(
            "PATH",
            format!("{}:{}", bin.display(), path.to_string_lossy()),
        )
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .args(["remote", "bootstrap", "builder", "--script"])
        .arg(&setup)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let log = std::fs::read_to_string(&log).unwrap();
    assert!(log.contains("uname -s && uname -m"), "{log}");
    assert!(log.contains("mkdir -p $HOME/'.local/bin'"), "{log}");
    assert!(log.contains("rsync -az"), "{log}");
    assert!(
        log.contains("example.com:$HOME/'.local/bin'/hyperlattice"),
        "{log}"
    );
    assert!(
        log.contains("chmod 755 $HOME/'.local/bin'/hyperlattice"),
        "{log}"
    );
    assert!(log.contains("sh -s"), "{log}");
    assert_eq!(
        std::fs::read_to_string(capture).unwrap(),
        "echo setup-complete\n"
    );
}

#[test]
fn agent_runs_the_bootstrapped_hyperlattice_executable_with_forwarded_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.path().join("agent-log");
    for tool in ["ssh", "rsync"] {
        std::fs::write(
            bin.join(tool),
            format!("#!/bin/sh\necho {tool} \"$@\" >> {}\n", log.display()),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(bin.join(tool), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
    }
    assert_eq!(
        remote(
            dir.path(),
            &["add", "builder", "example.com", "--path", "cloud/project"]
        )
        .status
        .code(),
        Some(0)
    );
    let path = std::env::var_os("PATH").unwrap_or_default();
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .current_dir(dir.path())
        .env(
            "PATH",
            format!("{}:{}", bin.display(), path.to_string_lossy()),
        )
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .args([
            "remote",
            "agent",
            "builder",
            "fix the cloud build",
            "--env",
            "CARGO_TERM_COLOR=always",
            "--",
            "--model",
            "gpt-5.2-codex",
            "--timeout",
            "600",
        ])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let log = std::fs::read_to_string(&log).unwrap();
    assert!(
        log.contains(
            r#"cd 'cloud/project' && CARGO_TERM_COLOR='always' $HOME/'.local/bin/hyperlattice' 'exec' 'fix the cloud build' '--model' 'gpt-5.2-codex' '--timeout' '600'"#
        ),
        "{log}"
    );
}

#[test]
fn snapshot_streams_a_remote_tarball_to_a_local_file() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.path().join("snapshot-log");
    std::fs::write(
        bin.join("ssh"),
        format!(
            "#!/bin/sh\necho ssh \"$@\" >> {}\nprintf archive\n",
            log.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(
        remote(
            dir.path(),
            &["add", "builder", "example.com", "--path", "cloud/project"]
        )
        .status
        .code(),
        Some(0)
    );
    let output_file = dir.path().join("snapshots/workspace.tar.gz");
    let path = std::env::var_os("PATH").unwrap_or_default();
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .current_dir(dir.path())
        .env(
            "PATH",
            format!("{}:{}", bin.display(), path.to_string_lossy()),
        )
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .args([
            "remote",
            "snapshot",
            "builder",
            output_file.to_str().unwrap(),
            "--exclude",
            "target/",
        ])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read_to_string(&output_file).unwrap(), "archive");
    let ssh_log = std::fs::read_to_string(&log).unwrap();
    assert!(
        ssh_log.contains("tar -czf - --exclude='target/' -C 'cloud/project' ."),
        "{ssh_log}"
    );

    let second = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .current_dir(dir.path())
        .env(
            "PATH",
            format!("{}:{}", bin.display(), path.to_string_lossy()),
        )
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .args([
            "remote",
            "snapshot",
            "builder",
            output_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(second.status.code(), Some(1));
    assert!(
        String::from_utf8(second.stderr)
            .unwrap()
            .contains("pass --force")
    );
}

#[test]
fn run_loads_remote_environment_variables_from_files() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.path().join("env-log");
    std::fs::write(
        bin.join("ssh"),
        format!("#!/bin/sh\necho ssh \"$@\" >> {}\n", log.display()),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(
        remote(
            dir.path(),
            &["add", "builder", "example.com", "--path", "cloud/project"]
        )
        .status
        .code(),
        Some(0)
    );
    let env_file = dir.path().join("remote.env");
    std::fs::write(
        &env_file,
        "# comment\nTOKEN_VALUE=from-file\nexport SECOND_VALUE=exported\n",
    )
    .unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .current_dir(dir.path())
        .env(
            "PATH",
            format!("{}:{}", bin.display(), path.to_string_lossy()),
        )
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .args([
            "remote",
            "run",
            "builder",
            "--env-file",
            env_file.to_str().unwrap(),
            "--env",
            "TOKEN_VALUE=cli-wins",
            "--",
            "printenv",
        ])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let ssh_log = std::fs::read_to_string(&log).unwrap();
    assert!(!ssh_log.contains("TOKEN_VALUE='from-file'"), "{ssh_log}");
    assert!(ssh_log.contains("SECOND_VALUE='exported'"), "{ssh_log}");
    assert!(ssh_log.contains("TOKEN_VALUE='cli-wins'"), "{ssh_log}");

    std::fs::write(&env_file, "not an assignment\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .current_dir(dir.path())
        .env(
            "PATH",
            format!("{}:{}", bin.display(), path.to_string_lossy()),
        )
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .args([
            "remote",
            "run",
            "builder",
            "--env-file",
            env_file.to_str().unwrap(),
            "--",
            "printenv",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("invalid environment line 1")
    );
}

#[test]
fn run_timeout_kills_a_hung_remote_command() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("ssh"), "#!/bin/sh\nsleep 5\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(
        remote(
            dir.path(),
            &["add", "builder", "example.com", "--path", "cloud/project"]
        )
        .status
        .code(),
        Some(0)
    );
    let path = std::env::var_os("PATH").unwrap_or_default();
    let started = std::time::Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .current_dir(dir.path())
        .env(
            "PATH",
            format!("{}:{}", bin.display(), path.to_string_lossy()),
        )
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .args([
            "remote",
            "run",
            "builder",
            "--timeout",
            "1",
            "--",
            "sleep",
            "30",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(124));
    assert!(started.elapsed() < std::time::Duration::from_secs(4));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("timed out after 1s")
    );

    let agent_started = std::time::Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .current_dir(dir.path())
        .env(
            "PATH",
            format!("{}:{}", bin.display(), path.to_string_lossy()),
        )
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .args([
            "remote",
            "agent",
            "builder",
            "inspect the workspace",
            "--timeout",
            "1",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(124));
    assert!(agent_started.elapsed() < std::time::Duration::from_secs(4));

    let output = remote(
        dir.path(),
        &["run", "builder", "--timeout", "0", "--", "true"],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("--timeout must be at least 1 second")
    );
}

#[test]
fn sync_transfer_controls_are_forwarded_to_rsync() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        remote(
            dir.path(),
            &["add", "builder", "example.com", "--path", "cloud/project"]
        )
        .status
        .code(),
        Some(0)
    );
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::fs::write(bin.join("ssh"), "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::write(
        bin.join("rsync"),
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$RSYNC_ARGS\"\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for tool in ["ssh", "rsync"] {
            std::fs::set_permissions(bin.join(tool), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
    }
    let local = dir.path().join("workspace");
    std::fs::create_dir(&local).unwrap();
    let rsync_args = dir.path().join("rsync-args");
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .env(
            "PATH",
            format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
        )
        .env("RSYNC_ARGS", &rsync_args)
        .args(["remote", "sync", "builder", "--local"])
        .arg(&local)
        .args(["--bwlimit", "512", "--checksum", "--partial", "--stats"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(
        std::fs::read_to_string(rsync_args)
            .unwrap()
            .contains("--bwlimit=512")
    );
}

#[test]
fn restore_streams_a_local_tarball_into_the_remote_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.path().join("restore-log");
    let capture = dir.path().join("captured-archive");
    std::fs::write(
        bin.join("ssh"),
        format!(
            "#!/bin/sh\necho ssh \"$@\" >> {}\ncase \"$*\" in *'tar -xzf'*) cat > {};; esac\n",
            log.display(),
            capture.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(
        remote(
            dir.path(),
            &["add", "builder", "example.com", "--path", "cloud/project"]
        )
        .status
        .code(),
        Some(0)
    );
    let input = dir.path().join("workspace.tar.gz");
    std::fs::write(&input, "archive-bytes").unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .current_dir(dir.path())
        .env(
            "PATH",
            format!("{}:{}", bin.display(), path.to_string_lossy()),
        )
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .args(["remote", "restore", "builder", input.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(std::fs::read_to_string(capture).unwrap(), "archive-bytes");
    let ssh_log = std::fs::read_to_string(log).unwrap();
    assert!(ssh_log.contains("mkdir -p 'cloud/project'"), "{ssh_log}");
    assert!(
        ssh_log.contains("tar -xzf - -C 'cloud/project'"),
        "{ssh_log}"
    );
}

#[test]
fn run_all_executes_across_multiple_workspaces() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.path().join("run-all-log");
    std::fs::write(
        bin.join("ssh"),
        format!("#!/bin/sh\necho ssh \"$@\" >> {}\n", log.display()),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    for name in ["one", "two"] {
        assert_eq!(
            remote(
                dir.path(),
                &["add", name, "example.com", "--path", "cloud/project"]
            )
            .status
            .code(),
            Some(0)
        );
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .current_dir(dir.path())
        .env(
            "PATH",
            format!("{}:{}", bin.display(), path.to_string_lossy()),
        )
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .args([
            "remote",
            "run-all",
            "one,two",
            "--timeout",
            "5",
            "--",
            "cargo",
            "test",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let log = std::fs::read_to_string(log).unwrap();
    assert_eq!(log.matches("'cargo' 'test'").count(), 2, "{log}");
    assert!(log.contains("example.com"), "{log}");
}

#[test]
fn tunnel_background_requests_ssh_detached_forwarding() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.path().join("tunnel-log");
    std::fs::write(
        bin.join("ssh"),
        format!("#!/bin/sh\necho ssh \"$@\" >> {}\n", log.display()),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(
        remote(
            dir.path(),
            &["add", "builder", "example.com", "--path", "cloud/project"]
        )
        .status
        .code(),
        Some(0)
    );
    let path = std::env::var_os("PATH").unwrap_or_default();
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .current_dir(dir.path())
        .env(
            "PATH",
            format!("{}:{}", bin.display(), path.to_string_lossy()),
        )
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .args([
            "remote",
            "tunnel",
            "builder",
            "--local",
            "3000:localhost:3000",
            "--background",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let log = std::fs::read_to_string(log).unwrap();
    assert!(log.contains("-N -f"), "{log}");
    assert!(log.contains("ExitOnForwardFailure=yes"), "{log}");
    assert!(log.contains("-L 3000:localhost:3000"), "{log}");
}

#[test]
fn sync_files_from_passes_upload_file_lists_to_rsync() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.path().join("sync-list-log");
    for tool in ["ssh", "rsync"] {
        std::fs::write(
            bin.join(tool),
            format!("#!/bin/sh\necho {tool} \"$@\" >> {}\n", log.display()),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(bin.join(tool), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
    }
    assert_eq!(
        remote(
            dir.path(),
            &["add", "builder", "example.com", "--path", "cloud/project"]
        )
        .status
        .code(),
        Some(0)
    );
    let list = dir.path().join("deploy-files.txt");
    std::fs::write(&list, "src/main.rs\nREADME.md\n").unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .current_dir(dir.path())
        .env(
            "PATH",
            format!("{}:{}", bin.display(), path.to_string_lossy()),
        )
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .args([
            "remote",
            "sync",
            "builder",
            "--files-from",
            list.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let log = std::fs::read_to_string(log).unwrap();
    assert!(
        log.contains(&format!("--files-from={}", list.display())),
        "{log}"
    );
}

#[test]
fn doctor_all_checks_every_configured_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for tool in ["ssh", "rsync"] {
        std::fs::write(bin.join(tool), "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(bin.join(tool), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
    }
    for name in ["one", "two"] {
        assert_eq!(
            remote(
                dir.path(),
                &["add", name, "example.com", "--path", "cloud/project"]
            )
            .status
            .code(),
            Some(0)
        );
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .current_dir(dir.path())
        .env(
            "PATH",
            format!("{}:{}", bin.display(), path.to_string_lossy()),
        )
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .args(["remote", "doctor", "--all", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let rows: Vec<serde_json::Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows.iter().any(|row| row["workspace"] == "one"));
    assert!(rows.iter().any(|row| row["workspace"] == "two"));
}

#[test]
fn remote_background_jobs_start_report_logs_status_and_stop() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.path().join("job-ssh-log");
    std::fs::write(
        bin.join("ssh"),
        format!(
            "#!/bin/sh\necho ssh \"$@\" >> {}\ncase \"$*\" in\n  *'nohup sh'*) printf '12345\\n' ;;\n  *'kill -0'*) printf 'running\\n' ;;\nesac\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::write(
        bin.join("rsync"),
        format!("#!/bin/sh\necho rsync \"$@\" >> {}\n", log.display()),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for tool in ["ssh", "rsync"] {
            std::fs::set_permissions(bin.join(tool), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
    }
    assert_eq!(
        remote(
            dir.path(),
            &["add", "builder", "example.com", "--path", "cloud/project"]
        )
        .status
        .code(),
        Some(0)
    );
    let path = std::env::var_os("PATH").unwrap_or_default();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
            .current_dir(dir.path())
            .env(
                "PATH",
                format!("{}:{}", bin.display(), path.to_string_lossy()),
            )
            .arg("--config-dir")
            .arg(dir.path().join("config"))
            .arg("--data-dir")
            .arg(dir.path().join("data"))
            .arg("remote")
            .args(args)
            .output()
            .unwrap()
    };
    let output = run(&[
        "run",
        "builder",
        "--background",
        "--job-name",
        "nightly-build",
        "--env",
        "MODE=it's fine",
        "--",
        "cargo",
        "test",
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Started remote job"), "{stdout}");
    assert!(stdout.contains("job nightly-build"), "{stdout}");
    assert!(stdout.contains("pid 12345"), "{stdout}");
    assert!(stdout.contains("output.log"), "{stdout}");
    let job = stdout
        .split_whitespace()
        .nth(3)
        .expect("job id in output")
        .to_owned();

    assert_eq!(job, "nightly-build");
    let invalid = run(&[
        "run",
        "builder",
        "--background",
        "--job-name",
        "../bad",
        "--",
        "true",
    ]);
    assert_eq!(invalid.status.code(), Some(1));
    let output = run(&["job-status", "builder", &job]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "running\n");
    let output = run(&["job-status", "builder", &job, "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let status: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(status["workspace"], "builder");
    assert_eq!(status["job"], job);
    assert_eq!(status["state"], "running");
    assert!(status["exit_status"].is_null(), "{status}");
    assert_eq!(run(&["job-log", "builder", &job]).status.code(), Some(0));
    assert_eq!(
        run(&[
            "job-log",
            "builder",
            &job,
            "--tail",
            "12",
            "--follow",
            "--timeout",
            "9",
        ])
        .status
        .code(),
        Some(0)
    );
    assert_eq!(
        run(&["job-log", "builder", &job, "--timeout", "0"])
            .status
            .code(),
        Some(1)
    );
    assert_eq!(
        run(&["job-log", "builder", &job, "--tail", "0"])
            .status
            .code(),
        Some(1)
    );
    assert_eq!(run(&["job-wait", "builder", &job]).status.code(), Some(0));
    assert_eq!(
        run(&["job-wait", "builder", &job, "--timeout", "7"])
            .status
            .code(),
        Some(0)
    );
    assert_eq!(
        run(&["job-wait", "builder", &job, "--timeout", "0"])
            .status
            .code(),
        Some(1)
    );
    let rerun = run(&["job-rerun", "builder", &job]);
    assert_eq!(rerun.status.code(), Some(0));
    assert!(
        String::from_utf8(rerun.stdout)
            .unwrap()
            .contains("Started remote job")
    );
    let named_rerun = run(&[
        "job-rerun",
        "builder",
        &job,
        "--job-name",
        "nightly-build-again",
    ]);
    assert_eq!(named_rerun.status.code(), Some(0));
    assert!(
        String::from_utf8(named_rerun.stdout)
            .unwrap()
            .contains("Started remote job nightly-build-again")
    );
    let download = dir.path().join("job-artifacts");
    let download_arg = download.to_string_lossy().into_owned();
    let output = run(&["job-download", "builder", &job, &download_arg]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::write(download.join("keep"), "local").unwrap();
    let occupied = run(&["job-download", "builder", &job, &download_arg]);
    assert_eq!(occupied.status.code(), Some(1));
    assert!(
        String::from_utf8(occupied.stderr)
            .unwrap()
            .contains("pass --force")
    );
    let invalid_timeout = run(&[
        "job-download",
        "builder",
        &job,
        &download_arg,
        "--force",
        "--timeout",
        "0",
    ]);
    assert_eq!(invalid_timeout.status.code(), Some(1));
    let forced = run(&[
        "job-download",
        "builder",
        &job,
        &download_arg,
        "--force",
        "--timeout",
        "7",
    ]);
    assert_eq!(
        forced.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&forced.stderr)
    );

    assert_eq!(run(&["job-stop", "builder", &job]).status.code(), Some(0));
    assert_eq!(
        run(&["job-stop", "builder", &job, "--force"]).status.code(),
        Some(0)
    );

    let ssh_log = std::fs::read_to_string(&log).unwrap();
    assert!(ssh_log.contains("nohup setsid sh"), "{ssh_log}");
    assert!(ssh_log.contains("nohup sh"), "{ssh_log}");
    assert!(ssh_log.contains("run.sh"), "{ssh_log}");
    assert!(ssh_log.contains("test ! -e"), "{ssh_log}");
    assert!(ssh_log.contains("remote job already exists"), "{ssh_log}");
    assert!(ssh_log.contains("chmod 700"), "{ssh_log}");
    assert!(ssh_log.contains("chmod 600"), "{ssh_log}");
    assert!(ssh_log.contains("cp "), "{ssh_log}");
    assert!(ssh_log.contains(".hyperlattice/jobs/"), "{ssh_log}");
    assert!(ssh_log.contains("output.log"), "{ssh_log}");
    assert!(ssh_log.contains("tail -n 12 -f"), "{ssh_log}");
    assert!(ssh_log.contains("rsync -az"), "{ssh_log}");
    assert!(
        ssh_log.contains(".hyperlattice/jobs/nightly-build/"),
        "{ssh_log}"
    );
    assert!(ssh_log.contains("job-artifacts/"), "{ssh_log}");
    assert!(ssh_log.contains("kill -0"), "{ssh_log}");
    assert!(ssh_log.contains("kill -TERM -"), "{ssh_log}");
    assert!(ssh_log.contains("kill -KILL -"), "{ssh_log}");
    assert!(ssh_log.contains("test 7 -gt 0"), "{ssh_log}");
    assert!(ssh_log.contains("exit 124"), "{ssh_log}");
    assert!(ssh_log.contains("code=$?"), "{ssh_log}");
    assert!(ssh_log.contains("status"), "{ssh_log}");
    assert!(
        ssh_log.contains("cat 'cloud/project'/'.hyperlattice/jobs/"),
        "{ssh_log}"
    );
    assert!(
        ssh_log.contains("job_pid=$(cat 'cloud/project'/'.hyperlattice/jobs/"),
        "{ssh_log}"
    );

    for invalid_job in ["../escape", ".", ".."] {
        let invalid = run(&["job-log", "builder", invalid_job]);
        assert_eq!(invalid.status.code(), Some(1), "{invalid_job}");
        assert!(
            String::from_utf8(invalid.stderr)
                .unwrap()
                .contains("remote job ids")
        );
    }
}

#[test]
fn remote_job_list_reports_single_and_fleet_workspaces() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.path().join("job-list-ssh-log");
    std::fs::write(
        bin.join("ssh"),
        format!(
            "#!/bin/sh\necho ssh \"$@\" >> {}\nprintf 'build-one\\tfinished\\t0\\nbuild-two\\trunning\\t-\\n'\n",
            log.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    for name in ["one", "two"] {
        assert_eq!(
            remote(
                dir.path(),
                &["add", name, "example.com", "--path", "cloud/project"]
            )
            .status
            .code(),
            Some(0)
        );
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
            .current_dir(dir.path())
            .env(
                "PATH",
                format!("{}:{}", bin.display(), path.to_string_lossy()),
            )
            .arg("--config-dir")
            .arg(dir.path().join("config"))
            .arg("--data-dir")
            .arg(dir.path().join("data"))
            .arg("remote")
            .args(args)
            .output()
            .unwrap()
    };
    let output = run(&["job-list", "one", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let rows: Vec<serde_json::Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows.iter().all(|row| row["workspace"] == "one"));
    assert_eq!(rows[0]["job"], "build-one");
    assert_eq!(rows[0]["state"], "finished");
    assert_eq!(rows[0]["exit_status"], "0");
    assert_eq!(rows[1]["state"], "running");

    let output = run(&["job-list", "--all"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("one\tbuild-one\tfinished\t0"), "{stdout}");
    assert!(stdout.contains("two\tbuild-two\trunning\t-"), "{stdout}");
    let ssh_log = std::fs::read_to_string(&log).unwrap();
    assert!(ssh_log.contains(".hyperlattice/jobs"), "{ssh_log}");
    assert!(ssh_log.matches("kill -0").count() >= 2, "{ssh_log}");

    let invalid = run(&["job-list", "--all", "one"]);
    assert_eq!(invalid.status.code(), Some(1));
}

#[test]
fn remote_job_clean_supports_dry_run_json_and_fleets() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.path().join("job-clean-ssh-log");
    std::fs::write(
        bin.join("ssh"),
        format!(
            "#!/bin/sh\necho ssh \"$@\" >> {}\nprintf 'build-one\\tcleaned\\nbuild-two\\tskipped-running\\n'\n",
            log.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    for name in ["one", "two"] {
        assert_eq!(
            remote(
                dir.path(),
                &["add", name, "example.com", "--path", "cloud/project"]
            )
            .status
            .code(),
            Some(0)
        );
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
            .current_dir(dir.path())
            .env(
                "PATH",
                format!("{}:{}", bin.display(), path.to_string_lossy()),
            )
            .arg("--config-dir")
            .arg(dir.path().join("config"))
            .arg("--data-dir")
            .arg(dir.path().join("data"))
            .arg("remote")
            .args(args)
            .output()
            .unwrap()
    };
    let output = run(&["job-clean", "one", "--dry-run", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let rows: Vec<serde_json::Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0]["workspace"], "one");
    assert_eq!(rows[0]["job"], "build-one");
    assert_eq!(rows[0]["action"], "cleaned");
    assert_eq!(rows[0]["dry_run"], true);
    assert_eq!(rows[1]["action"], "skipped-running");

    let output = run(&["job-clean", "--all"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("one\tbuild-one\tcleaned"), "{stdout}");
    assert!(
        stdout.contains("two\tbuild-two\tskipped-running"),
        "{stdout}"
    );
    let ssh_log = std::fs::read_to_string(&log).unwrap();
    assert!(ssh_log.contains("rm -rf"), "{ssh_log}");
    assert!(ssh_log.matches("kill -0").count() >= 2, "{ssh_log}");

    let invalid = run(&["job-clean", "--all", "one"]);
    assert_eq!(invalid.status.code(), Some(1));
}

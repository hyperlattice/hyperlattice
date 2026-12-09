use std::process::{Command, Output};

fn hyperlattice(home: &std::path::Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hyperlattice"));
    command
        .arg("--engine")
        .arg("fake")
        .arg("--home")
        .arg(home)
        .args(args);
    command.output().unwrap()
}

fn hyperlattice_with_mux_token(home: &std::path::Path, args: &[&str], token: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hyperlattice"));
    command
        .arg("--engine")
        .arg("fake")
        .arg("--home")
        .arg(home)
        .args(args)
        .env("HYPERLATTICE_MUX_TOKEN", token);
    command.output().unwrap()
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "command failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn structured_worker_lifecycle_with_fake_engine() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();

    let init = hyperlattice(home, &["orchestrate", "init", "--name", "test"]);
    assert_success(&init);

    let spawn = hyperlattice(
        home,
        &[
            "orchestrate",
            "spawn",
            "worker-a",
            "--prompt",
            "test the orchestrator",
        ],
    );
    assert_success(&spawn);

    let wait = hyperlattice(
        home,
        &["orchestrate", "wait", "worker-a", "--timeout", "20s"],
    );
    assert_success(&wait);
    let text = String::from_utf8_lossy(&wait.stdout);
    assert!(text.contains("worker-a\tdone"), "{text}");

    let read = hyperlattice(home, &["orchestrate", "read", "worker-a", "--tail", "120"]);
    assert_success(&read);
    assert!(
        String::from_utf8_lossy(&read.stdout).contains("token refresh"),
        "{}",
        String::from_utf8_lossy(&read.stdout)
    );

    let events = hyperlattice(home, &["orchestrate", "events", "--tail", "20"]);
    assert_success(&events);
    let text = String::from_utf8_lossy(&events.stdout);
    assert!(text.contains("worker_completed"), "{text}");
}

#[cfg(unix)]
#[test]
fn pty_worker_can_be_sent_input_and_cancelled() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    assert_success(&hyperlattice(home, &["orchestrate", "init"]));
    let spawn = hyperlattice(
        home,
        &[
            "orchestrate",
            "spawn",
            "pty-worker",
            "--driver",
            "pty",
            "--cmd",
            "exec /bin/sh",
        ],
    );
    assert_success(&spawn);
    let list = hyperlattice(home, &["orchestrate", "ls"]);
    assert_success(&list);
    assert!(
        String::from_utf8_lossy(&list.stdout).contains("pty-worker\trunning\tpty\tsession:"),
        "{}",
        String::from_utf8_lossy(&list.stdout)
    );
    assert_success(&hyperlattice(
        home,
        &[
            "orchestrate",
            "send",
            "pty-worker",
            "echo orchestrate-pty-ok",
        ],
    ));

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let read = hyperlattice(home, &["orchestrate", "read", "pty-worker", "--tail", "40"]);
        assert_success(&read);
        if String::from_utf8_lossy(&read.stdout).contains("orchestrate-pty-ok") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "pty output did not appear: {}",
            String::from_utf8_lossy(&read.stdout)
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    assert_success(&hyperlattice(
        home,
        &["orchestrate", "cancel", "pty-worker"],
    ));
    assert_success(&hyperlattice(
        home,
        &["orchestrate", "cancel", "pty-worker"],
    ));
    let status = hyperlattice(home, &["orchestrate", "status", "pty-worker"]);
    assert_success(&status);
    assert!(String::from_utf8_lossy(&status.stdout).contains("pty-worker\tcancelled"));
    let _ = hyperlattice(home, &["mux", "server", "stop"]);
}

#[cfg(unix)]
#[test]
fn clean_exit_pty_worker_keeps_output() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    hyperlattice(home, &["orchestrate", "init", "--name", "test"]);
    let spawn = hyperlattice(
        home,
        &[
            "orchestrate",
            "spawn",
            "exit-worker",
            "--driver",
            "pty",
            "--cmd",
            "echo clean-exit-ok",
        ],
    );
    assert_success(&spawn);
    let wait = hyperlattice(
        home,
        &["orchestrate", "wait", "exit-worker", "--timeout", "5s"],
    );
    assert_success(&wait);
    assert!(String::from_utf8_lossy(&wait.stdout).contains("exit-worker	done"));
    let read = hyperlattice(
        home,
        &["orchestrate", "read", "exit-worker", "--tail", "20"],
    );
    assert_success(&read);
    assert!(String::from_utf8_lossy(&read.stdout).contains("clean-exit-ok"));

    assert_success(&hyperlattice(
        home,
        &["orchestrate", "cancel", "exit-worker"],
    ));
    let status = hyperlattice(home, &["orchestrate", "status", "exit-worker"]);
    assert_success(&status);
    assert!(String::from_utf8_lossy(&status.stdout).contains("exit-worker	done"));
    let read = hyperlattice(
        home,
        &["orchestrate", "read", "exit-worker", "--tail", "20"],
    );
    assert_success(&read);
    assert!(String::from_utf8_lossy(&read.stdout).contains("clean-exit-ok"));
}

#[test]
fn idle_worker_can_be_cancelled() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    assert_success(&hyperlattice(home, &["orchestrate", "init"]));
    assert_success(&hyperlattice(
        home,
        &["orchestrate", "spawn", "idle-worker"],
    ));
    assert_success(&hyperlattice(
        home,
        &["orchestrate", "cancel", "idle-worker"],
    ));
    let status = hyperlattice(home, &["orchestrate", "status", "idle-worker"]);
    assert_success(&status);
    assert!(String::from_utf8_lossy(&status.stdout).contains("idle-worker\tcancelled"));
}

#[test]
fn structured_provider_accounts_use_canonical_schema_ids() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    assert_success(&hyperlattice(home, &["orchestrate", "init"]));
    assert_success(&hyperlattice(
        home,
        &[
            "orchestrate",
            "spawn",
            "claude-worker",
            "--provider",
            "claude",
            "--prompt",
            "test canonical accounts",
        ],
    ));
    let status = hyperlattice(home, &["orchestrate", "status", "claude-worker", "--json"]);
    assert_success(&status);
    let worker: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(worker["driver"]["kind"], "structured");
    assert_eq!(worker["driver"]["provider"], "claude");
    assert!(
        worker["driver"]["account"]
            .as_str()
            .is_some_and(|id| { uuid::Uuid::parse_str(id).is_ok() }),
        "{}",
        worker["driver"]["account"]
    );
    let wait = hyperlattice(
        home,
        &["orchestrate", "wait", "claude-worker", "--timeout", "20s"],
    );
    assert_success(&wait);
    assert!(
        String::from_utf8_lossy(&wait.stdout).contains("claude-worker	done"),
        "{}",
        String::from_utf8_lossy(&wait.stdout)
    );
}

#[cfg(unix)]
#[test]
fn moved_pty_worker_follows_the_pane_and_can_be_cancelled() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    assert_success(&hyperlattice(home, &["orchestrate", "init"]));
    assert_success(&hyperlattice(
        home,
        &[
            "orchestrate",
            "spawn",
            "moving-worker",
            "--driver",
            "pty",
            "--cmd",
            "exec /bin/sh",
        ],
    ));
    let target = hyperlattice(
        home,
        &["mux", "new", "move-target", "--keep-open", "--", "/bin/sh"],
    );
    assert_success(&target);
    let target_session = String::from_utf8_lossy(&target.stdout).trim().to_owned();
    let before = hyperlattice(home, &["orchestrate", "status", "moving-worker", "--json"]);
    assert_success(&before);
    let before: serde_json::Value = serde_json::from_slice(&before.stdout).unwrap();
    let pane = before["driver"]["pane"].as_str().unwrap();
    assert_success(&hyperlattice(
        home,
        &[
            "mux",
            "pane",
            "move",
            pane,
            "--to-session",
            "move-target",
            "--new-window",
        ],
    ));

    let after = hyperlattice(home, &["orchestrate", "status", "moving-worker", "--json"]);
    assert_success(&after);
    let after: serde_json::Value = serde_json::from_slice(&after.stdout).unwrap();
    assert_eq!(after["status"], "running");
    assert_eq!(after["driver"]["session"], target_session);
    assert!(after["error"].is_null(), "{after}");

    assert_success(&hyperlattice(
        home,
        &["orchestrate", "cancel", "moving-worker"],
    ));
    let status = hyperlattice(home, &["orchestrate", "status", "moving-worker"]);
    assert_success(&status);
    assert!(String::from_utf8_lossy(&status.stdout).contains("moving-worker	cancelled"));
    let _ = hyperlattice(home, &["mux", "server", "stop"]);
}

#[cfg(unix)]
#[test]
fn failed_pty_attach_does_not_change_shared_focus() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    assert_success(&hyperlattice(home, &["orchestrate", "init"]));
    assert_success(&hyperlattice(
        home,
        &[
            "orchestrate",
            "spawn",
            "attach-worker",
            "--driver",
            "pty",
            "--cmd",
            "exec /bin/sh",
        ],
    ));
    assert_success(&hyperlattice(
        home,
        &[
            "mux",
            "new",
            "attach-target",
            "--keep-open",
            "--",
            "/bin/sh",
        ],
    ));
    let before = hyperlattice(home, &["orchestrate", "status", "attach-worker", "--json"]);
    assert_success(&before);
    let before: serde_json::Value = serde_json::from_slice(&before.stdout).unwrap();
    let pane = before["driver"]["pane"].as_str().unwrap();
    assert_success(&hyperlattice(
        home,
        &[
            "mux",
            "pane",
            "move",
            pane,
            "--to-session",
            "attach-target",
            "--new-window",
            "--focus=false",
        ],
    ));
    let focus = |home: &std::path::Path| {
        let inspect = hyperlattice(home, &["mux", "inspect", "attach-target", "--json"]);
        assert_success(&inspect);
        let inspect: serde_json::Value = serde_json::from_slice(&inspect.stdout).unwrap();
        inspect["windows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|window| window["active"] == true)
            .unwrap()["focused_pane"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let before_focus = focus(home);
    assert_ne!(before_focus, pane);
    let attach = hyperlattice(home, &["orchestrate", "attach", "attach-worker"]);
    assert!(!attach.status.success());
    assert_eq!(focus(home), before_focus);
    let _ = hyperlattice(home, &["mux", "server", "stop"]);
}

#[cfg(unix)]
#[test]
fn rejected_remote_endpoint_does_not_register_worker() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    assert_success(&hyperlattice(home, &["orchestrate", "init"]));
    let spawn = hyperlattice(
        home,
        &[
            "orchestrate",
            "spawn",
            "remote-worker",
            "--driver",
            "pty",
            "--cmd",
            "echo nope",
            "--server",
            "tcp://203.0.113.10:4400",
        ],
    );
    assert!(!spawn.status.success());
    let list = hyperlattice(home, &["orchestrate", "ls"]);
    assert_success(&list);
    assert!(!String::from_utf8_lossy(&list.stdout).contains("remote-worker"));
}

#[cfg(unix)]
#[test]
fn remote_tcp_pty_workers_refresh_through_their_endpoint() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    assert_success(&hyperlattice(home, &["orchestrate", "init"]));
    assert_success(&hyperlattice(home, &["mux", "server", "start"]));
    let server_path = home.join("mux/server.json");
    let mut server_bytes = Vec::new();
    for _ in 0..100 {
        if let Ok(bytes) = std::fs::read(&server_path) {
            server_bytes = bytes;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let server: serde_json::Value = serde_json::from_slice(&server_bytes).unwrap();
    let endpoint = server["endpoint"].as_str().unwrap().to_owned();
    let token = server["token"].as_str().unwrap().to_owned();
    for index in 0..3 {
        assert_success(&hyperlattice_with_mux_token(
            home,
            &[
                "orchestrate",
                "spawn",
                &format!("remote-worker-{index}"),
                "--driver",
                "pty",
                "--server",
                &endpoint,
                "--cmd",
                "exec /bin/sh",
            ],
            &token,
        ));
    }
    let list = hyperlattice_with_mux_token(home, &["orchestrate", "ls"], &token);
    assert_success(&list);
    let text = String::from_utf8_lossy(&list.stdout);
    for index in 0..3 {
        assert!(
            text.contains(&format!("remote-worker-{index}	running	pty")),
            "{text}"
        );
    }
    let _ = hyperlattice(home, &["mux", "server", "stop"]);
}

#[cfg(target_os = "linux")]
#[test]
fn clean_exit_pty_workers_release_mux_transport_resources() {
    fn counts(home: &std::path::Path) -> (usize, usize) {
        let server: serde_json::Value =
            serde_json::from_slice(&std::fs::read(home.join("mux/server.json")).unwrap()).unwrap();
        let pid = server["pid"].as_u64().unwrap();
        (
            std::fs::read_dir(format!("/proc/{pid}/fd"))
                .unwrap()
                .count(),
            std::fs::read_dir(format!("/proc/{pid}/task"))
                .unwrap()
                .count(),
        )
    }

    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    assert_success(&hyperlattice(home, &["orchestrate", "init"]));
    for index in 0..4 {
        assert_success(&hyperlattice(
            home,
            &[
                "orchestrate",
                "spawn",
                &format!("resource-worker-{index}"),
                "--driver",
                "pty",
                "--cmd",
                "echo resource-ok",
            ],
        ));
    }
    let before = counts(home);
    assert_success(&hyperlattice(
        home,
        &[
            "orchestrate",
            "wait",
            "--timeout",
            "10s",
            "resource-worker-0",
            "resource-worker-1",
            "resource-worker-2",
            "resource-worker-3",
        ],
    ));
    std::thread::sleep(std::time::Duration::from_millis(300));
    let after = counts(home);
    assert!(
        after.0 <= before.0 + 1 && after.1 <= before.1 + 1,
        "mux transport resources leaked: before={before:?} after={after:?}"
    );
    let _ = hyperlattice(home, &["mux", "server", "stop"]);
}

fn init_git_repo(path: &std::path::Path) {
    std::fs::create_dir_all(path).unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.email", "test@example.com"],
        vec!["config", "user.name", "Test"],
    ] {
        let output = Command::new("git")
            .current_dir(path)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    std::fs::write(path.join("tracked.txt"), "base\n").unwrap();
    for args in [
        vec!["add", "tracked.txt"],
        vec!["commit", "-q", "-m", "base"],
    ] {
        let output = Command::new("git")
            .current_dir(path)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn wait_rejects_unknown_worker_labels() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    assert_success(&hyperlattice(home, &["orchestrate", "init"]));
    let wait = hyperlattice(
        home,
        &["orchestrate", "wait", "missing-worker", "--timeout", "20ms"],
    );
    assert!(!wait.status.success());
    assert!(
        String::from_utf8_lossy(&wait.stderr).contains("no worker matches"),
        "{}",
        String::from_utf8_lossy(&wait.stderr)
    );
}

#[test]
fn cancelled_structured_worker_rejects_new_prompts() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    assert_success(&hyperlattice(home, &["orchestrate", "init"]));
    assert_success(&hyperlattice(
        home,
        &["orchestrate", "spawn", "cancelled-worker"],
    ));
    assert_success(&hyperlattice(
        home,
        &["orchestrate", "cancel", "cancelled-worker"],
    ));
    let send = hyperlattice(
        home,
        &["orchestrate", "send", "cancelled-worker", "restart"],
    );
    assert!(!send.status.success());
    assert!(
        String::from_utf8_lossy(&send.stderr).contains("cancelled"),
        "{}",
        String::from_utf8_lossy(&send.stderr)
    );
}

#[test]
fn read_diff_json_is_machine_readable() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path().join("home");
    let repo = temporary.path().join("repo");
    std::fs::create_dir(&home).unwrap();
    init_git_repo(&repo);
    assert_success(&hyperlattice(&home, &["orchestrate", "init"]));
    assert_success(&hyperlattice(
        &home,
        &[
            "orchestrate",
            "spawn",
            "diff-worker",
            "--cwd",
            repo.to_str().unwrap(),
        ],
    ));
    let read = hyperlattice(
        &home,
        &["orchestrate", "read", "diff-worker", "--diff", "--json"],
    );
    assert_success(&read);
    let value: serde_json::Value = serde_json::from_slice(&read.stdout).unwrap();
    assert_eq!(value["worker"]["label"], "diff-worker");
    assert!(value["diff"].is_string(), "{value}");
}

#[cfg(unix)]
#[test]
fn duplicate_worktree_spawn_does_not_create_git_side_effects() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path().join("home");
    let repo = temporary.path().join("repo");
    std::fs::create_dir(&home).unwrap();
    init_git_repo(&repo);
    assert_success(&hyperlattice(&home, &["orchestrate", "init"]));
    assert_success(&hyperlattice(
        &home,
        &[
            "orchestrate",
            "spawn",
            "duplicate-worker",
            "--driver",
            "pty",
            "--cmd",
            "echo first",
            "--worktree",
            "--branch",
            "first-branch",
            "--cwd",
            repo.to_str().unwrap(),
        ],
    ));
    let duplicate = hyperlattice(
        &home,
        &[
            "orchestrate",
            "spawn",
            "duplicate-worker",
            "--driver",
            "pty",
            "--cmd",
            "echo duplicate",
            "--worktree",
            "--branch",
            "leaked-branch",
            "--cwd",
            repo.to_str().unwrap(),
        ],
    );
    assert!(!duplicate.status.success());
    assert!(
        String::from_utf8_lossy(&duplicate.stderr).contains("already exists"),
        "{}",
        String::from_utf8_lossy(&duplicate.stderr)
    );
    assert!(!repo.join(".worktrees/leaked-branch").exists());
    let branches = Command::new("git")
        .current_dir(&repo)
        .args(["branch", "--list", "leaked-branch"])
        .output()
        .unwrap();
    assert!(
        branches.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&branches.stdout)
    );
    let _ = hyperlattice(&home, &["mux", "server", "stop"]);
}

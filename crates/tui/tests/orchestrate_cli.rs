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

#[test]
fn configure_updates_a_structured_worker_for_future_prompts() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    assert_success(&hyperlattice(home, &["orchestrate", "init"]));
    assert_success(&hyperlattice(
        home,
        &["orchestrate", "spawn", "configurable"],
    ));
    let configure = hyperlattice(
        home,
        &[
            "orchestrate",
            "configure",
            "configurable",
            "--provider",
            "codex",
            "--model",
            "codex-large",
            "--effort",
            "high",
            "--json",
        ],
    );
    assert_success(&configure);
    let worker: serde_json::Value = serde_json::from_slice(&configure.stdout).unwrap();
    assert_eq!(worker["driver"]["provider"], "codex");
    assert_eq!(worker["driver"]["model"], "codex-large");
    assert_eq!(worker["driver"]["effort"], "high");
    assert_eq!(worker["driver"]["provider_wide_account"], true);

    let reconfigure = hyperlattice(
        home,
        &[
            "orchestrate",
            "configure",
            "configurable",
            "--provider",
            "claude",
            "--json",
        ],
    );
    assert_success(&reconfigure);
    let worker: serde_json::Value = serde_json::from_slice(&reconfigure.stdout).unwrap();
    assert_eq!(worker["driver"]["provider"], "claude");
    assert!(worker["driver"]["model"].is_null());
    assert!(worker["driver"]["effort"].is_null());

    let reconfigure = hyperlattice(
        home,
        &[
            "orchestrate",
            "configure",
            "configurable",
            "--model",
            "claude-large",
            "--effort",
            "medium",
            "--json",
        ],
    );
    assert_success(&reconfigure);
    let clear = hyperlattice(
        home,
        &[
            "orchestrate",
            "configure",
            "configurable",
            "--clear-model",
            "--clear-effort",
            "--json",
        ],
    );
    assert_success(&clear);
    let worker: serde_json::Value = serde_json::from_slice(&clear.stdout).unwrap();
    assert!(worker["driver"]["model"].is_null());
    assert!(worker["driver"]["effort"].is_null());
    assert_eq!(worker["driver"]["clear_model"], true);
    assert_eq!(worker["driver"]["clear_effort"], true);

    assert_success(&hyperlattice(
        home,
        &[
            "orchestrate",
            "send",
            "configurable",
            "explain the token refresh",
        ],
    ));
    let wait = hyperlattice(
        home,
        &["orchestrate", "wait", "configurable", "--timeout", "20s"],
    );
    assert_success(&wait);
    assert!(String::from_utf8_lossy(&wait.stdout).contains("configurable	done"));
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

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

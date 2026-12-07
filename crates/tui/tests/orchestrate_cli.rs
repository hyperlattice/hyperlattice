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

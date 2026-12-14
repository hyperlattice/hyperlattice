use std::fs::File;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

fn command(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hyperlattice"));
    command
        .arg("--engine")
        .arg("fake")
        .arg("--config-dir")
        .arg(dir.join("config"))
        .arg("--data-dir")
        .arg(dir.join("data"))
        .arg("automation");
    command
}

fn run(dir: &Path, args: &[&str]) -> Output {
    command(dir).args(args).output().unwrap()
}

fn add_pooled_automation(dir: &Path) {
    let output = run(
        dir,
        &[
            "add",
            "nightly",
            "summarize the repository",
            "--every",
            "1h",
            "--cwd",
            dir.to_str().unwrap(),
            "--pool",
            "builders",
            "--pool-limit",
            "1",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn wait_for(condition: impl Fn() -> bool, timeout: Duration, what: &str) {
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        if condition() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out waiting for {what}");
}

fn runs_count(dir: &Path, name: &str) -> u64 {
    let output = run(dir, &["ls", "--json"]);
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    json[name]["runs"].as_u64().unwrap()
}

fn lock_slot(dir: &Path, pool: &str, index: u64) -> File {
    let pool_dir = dir.join("data/automation-pools").join(pool);
    std::fs::create_dir_all(&pool_dir).unwrap();
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(pool_dir.join(format!("{index}.pid")))
        .unwrap();
    file.try_lock().unwrap();
    file
}

struct SchedulerGuard<'a> {
    dir: &'a Path,
}

impl Drop for SchedulerGuard<'_> {
    fn drop(&mut self) {
        let _ = run(self.dir, &["stop"]);
    }
}

#[test]
fn the_scheduler_defers_due_automations_until_a_pool_opens() {
    let dir = tempfile::tempdir().unwrap();
    add_pooled_automation(dir.path());
    let slot = lock_slot(dir.path(), "builders", 0);

    let output = run(dir.path(), &["start"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let _scheduler = SchedulerGuard { dir: dir.path() };
    wait_for(
        || dir.path().join("data/automation-daemon.pid").exists(),
        Duration::from_secs(5),
        "the scheduler to start",
    );
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(runs_count(dir.path(), "nightly"), 0);

    drop(slot);
    wait_for(
        || runs_count(dir.path(), "nightly") == 1,
        Duration::from_secs(8),
        "the queued automation to run",
    );
}

#[test]
fn pooled_automations_are_stored_and_listed() {
    let dir = tempfile::tempdir().unwrap();
    add_pooled_automation(dir.path());

    let output = run(dir.path(), &["ls", "--json"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["nightly"]["pool"], "builders");
    assert_eq!(json["nightly"]["pool_limit"], 1);

    let output = run(dir.path(), &["ls"]);
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("POOL"), "{stdout}");
    assert!(stdout.contains("builders/1"), "{stdout}");
}

#[test]
fn a_manual_run_waits_for_a_full_pool_then_runs() {
    let dir = tempfile::tempdir().unwrap();
    add_pooled_automation(dir.path());
    let slot = lock_slot(dir.path(), "builders", 0);

    let mut waiting = command(dir.path())
        .args(["run", "nightly"])
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        waiting.try_wait().unwrap().is_none(),
        "automation run did not wait for the full pool"
    );

    drop(slot);
    let output = waiting.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let output = run(dir.path(), &["ls", "--json"]);
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["nightly"]["runs"], 1);
    assert_eq!(json["nightly"]["last_success"], true);
}

#[test]
fn pool_limits_are_shared_and_pool_names_cannot_escape() {
    let dir = tempfile::tempdir().unwrap();
    let base = [
        "add",
        "first",
        "summarize the repository",
        "--every",
        "1h",
        "--cwd",
        dir.path().to_str().unwrap(),
        "--pool",
        "shared",
        "--pool-limit",
        "3",
    ];
    let output = run(dir.path(), &base);
    assert!(output.status.success());

    let output = run(
        dir.path(),
        &[
            "add",
            "second",
            "summarize the repository",
            "--every",
            "1h",
            "--cwd",
            dir.path().to_str().unwrap(),
            "--pool",
            "shared",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = run(dir.path(), &["ls", "--json"]);
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["second"]["pool_limit"], 3);

    let output = run(
        dir.path(),
        &[
            "add",
            "conflicting",
            "summarize the repository",
            "--every",
            "1h",
            "--cwd",
            dir.path().to_str().unwrap(),
            "--pool",
            "shared",
            "--pool-limit",
            "2",
        ],
    );
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("already uses limit 3"));

    let output = run(
        dir.path(),
        &[
            "add",
            "dotdot",
            "summarize the repository",
            "--every",
            "1h",
            "--cwd",
            dir.path().to_str().unwrap(),
            "--pool",
            "..",
        ],
    );
    assert!(!output.status.success());
}

#[test]
fn the_scheduler_runs_never_started_automations_before_repeats() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["alpha", "beta"] {
        let output = run(
            dir.path(),
            &[
                "add",
                name,
                "summarize the repository",
                "--every",
                "1s",
                "--cwd",
                dir.path().to_str().unwrap(),
                "--pool",
                "fair",
                "--pool-limit",
                "1",
            ],
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let output = run(dir.path(), &["start"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let _scheduler = SchedulerGuard { dir: dir.path() };
    wait_for(
        || runs_count(dir.path(), "alpha") >= 1 && runs_count(dir.path(), "beta") >= 1,
        Duration::from_secs(12),
        "both pooled automations to run",
    );
}

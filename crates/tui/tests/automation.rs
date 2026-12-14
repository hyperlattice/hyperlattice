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

fn runs_count(dir: &Path) -> u64 {
    let output = run(dir, &["ls", "--json"]);
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    json["nightly"]["runs"].as_u64().unwrap()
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
    let pool = dir.path().join("data/automation-pools/builders");
    std::fs::create_dir_all(&pool).unwrap();
    let slot = pool.join("0.pid");
    std::fs::write(&slot, format!("{}\n", std::process::id())).unwrap();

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
    assert_eq!(runs_count(dir.path()), 0);

    std::fs::remove_file(&slot).unwrap();
    wait_for(
        || runs_count(dir.path()) == 1,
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
    let pool = dir.path().join("data/automation-pools/builders");
    std::fs::create_dir_all(&pool).unwrap();
    let slot = pool.join("0.pid");
    std::fs::write(&slot, format!("{}\n", std::process::id())).unwrap();

    let mut waiting = command(dir.path())
        .args(["run", "nightly"])
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        waiting.try_wait().unwrap().is_none(),
        "automation run did not wait for the full pool"
    );
    waiting.kill().unwrap();
    waiting.wait().unwrap();

    std::fs::remove_file(&slot).unwrap();
    let output = run(dir.path(), &["run", "nightly"]);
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

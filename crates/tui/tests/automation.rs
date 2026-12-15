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

fn automation_json(dir: &Path, name: &str) -> serde_json::Value {
    let output = run(dir, &["ls", "--json"]);
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    json[name].clone()
}

fn runs_count(dir: &Path, name: &str) -> u64 {
    automation_json(dir, name)["runs"].as_u64().unwrap()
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

fn add_gated_automation(dir: &Path, name: &str, gate: &str) {
    let output = run(
        dir,
        &[
            "add",
            name,
            "summarize the repository",
            "--every",
            "1h",
            "--cwd",
            dir.to_str().unwrap(),
            "--gate",
            gate,
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn start_scheduler(dir: &Path) -> SchedulerGuard<'_> {
    let output = run(dir, &["start"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    wait_for(
        || dir.join("data/automation-daemon.pid").exists(),
        Duration::from_secs(5),
        "the scheduler to start",
    );
    SchedulerGuard { dir }
}

#[test]
fn failing_gates_skip_scheduled_runs_and_manual_runs_bypass_them() {
    let dir = tempfile::tempdir().unwrap();
    add_gated_automation(
        dir.path(),
        "gated",
        "printf 'gate-out'; printf 'gate-err' >&2; exit 1",
    );
    let _scheduler = start_scheduler(dir.path());

    wait_for(
        || !automation_json(dir.path(), "gated")["last_gate_skipped_at"].is_null(),
        Duration::from_secs(8),
        "the gate to skip the scheduled run",
    );
    let json = automation_json(dir.path(), "gated");
    assert_eq!(json["runs"], 0);
    assert!(json["last_success"].is_null());
    assert!(json["last_error"].as_str().unwrap().contains("gate exited"));

    let logs = std::fs::read_dir(dir.path().join("data/automation-logs"))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let skipped = logs
        .iter()
        .filter(|name| name.ends_with("-gate-skipped.log"))
        .collect::<Vec<_>>();
    assert_eq!(skipped.len(), 1, "{logs:?}");
    let log =
        std::fs::read_to_string(dir.path().join("data/automation-logs").join(skipped[0])).unwrap();
    assert!(log.contains("gate-out"), "{log}");
    assert!(log.contains("gate-err"), "{log}");

    std::thread::sleep(Duration::from_millis(1200));
    let logs_after = std::fs::read_dir(dir.path().join("data/automation-logs"))
        .unwrap()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .ends_with("-gate-skipped.log")
        })
        .count();
    assert_eq!(logs_after, 1, "the failed gate was retried early");

    let output = run(dir.path(), &["run", "gated"]);
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let json = automation_json(dir.path(), "gated");
    assert_eq!(json["runs"], 1);
    assert_eq!(json["last_success"], true);
    assert!(json["last_gate_skipped_at"].is_null());
}

#[test]
fn passing_gates_allow_scheduled_runs() {
    let dir = tempfile::tempdir().unwrap();
    add_gated_automation(dir.path(), "gated", "touch gate-passed");
    let _scheduler = start_scheduler(dir.path());

    wait_for(
        || runs_count(dir.path(), "gated") == 1,
        Duration::from_secs(8),
        "the gated automation to run",
    );
    assert!(dir.path().join("gate-passed").exists());
}

#[test]
fn full_pools_do_not_execute_gates() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        dir.path(),
        &[
            "add",
            "gated",
            "summarize the repository",
            "--every",
            "1h",
            "--cwd",
            dir.path().to_str().unwrap(),
            "--gate",
            "touch gate-ran; exit 1",
            "--pool",
            "builders",
            "--pool-limit",
            "1",
        ],
    );
    assert!(output.status.success());
    let slot = lock_slot(dir.path(), "builders", 0);
    let _scheduler = start_scheduler(dir.path());

    std::thread::sleep(Duration::from_millis(1200));
    assert!(!dir.path().join("gate-ran").exists());
    assert!(automation_json(dir.path(), "gated")["last_gate_skipped_at"].is_null());
    drop(slot);
}

#[test]
fn failing_gates_do_not_starve_unattempted_pool_peers() {
    let dir = tempfile::tempdir().unwrap();
    for (name, gate) in [("alpha", "sleep 1; exit 1"), ("beta", "exit 0")] {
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
                "--gate",
                gate,
                "--pool",
                "gated-fair",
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
    let _scheduler = start_scheduler(dir.path());

    wait_for(
        || runs_count(dir.path(), "beta") >= 1,
        Duration::from_secs(12),
        "the unattempted pooled automation to run despite gate skips",
    );
    let alpha = automation_json(dir.path(), "alpha");
    assert_eq!(alpha["runs"], 0);
    assert!(!alpha["last_gate_skipped_at"].is_null());
}

#[test]
fn subprocess_pipe_holders_do_not_delay_gate_skip_records() {
    let dir = tempfile::tempdir().unwrap();
    add_gated_automation(dir.path(), "gated", "sleep 5 & exit 1");
    let _scheduler = start_scheduler(dir.path());

    wait_for(
        || !automation_json(dir.path(), "gated")["last_gate_skipped_at"].is_null(),
        Duration::from_secs(4),
        "the gate skip to be recorded without waiting for pipe EOF",
    );
}

#[cfg(unix)]
fn process_alive(pid: u32) -> bool {
    Command::new("kill")
        .arg("-0")
        .arg(pid.to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(unix)]
#[test]
fn stopping_the_scheduler_stops_running_gate_processes() {
    let dir = tempfile::tempdir().unwrap();
    add_gated_automation(
        dir.path(),
        "gated",
        "trap 'exit 0' TERM; printf '%s' $$ > gate-shell.pid; sleep 20 & printf '%s' $! > gate-sleep.pid; wait",
    );
    let _scheduler = start_scheduler(dir.path());
    wait_for(
        || {
            std::fs::read_to_string(dir.path().join("gate-shell.pid"))
                .is_ok_and(|text| !text.is_empty())
                && std::fs::read_to_string(dir.path().join("gate-sleep.pid"))
                    .is_ok_and(|text| !text.is_empty())
        },
        Duration::from_secs(5),
        "the gate process tree to start",
    );
    let shell_pid: u32 = std::fs::read_to_string(dir.path().join("gate-shell.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let sleep_pid: u32 = std::fs::read_to_string(dir.path().join("gate-sleep.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();

    let output = run(dir.path(), &["stop"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    wait_for(
        || !process_alive(shell_pid) && !process_alive(sleep_pid),
        Duration::from_secs(5),
        "the gate process tree to stop",
    );
}

#[cfg(unix)]
#[test]
fn stopping_a_trapped_gate_does_not_launch_the_agent() {
    let dir = tempfile::tempdir().unwrap();
    add_gated_automation(
        dir.path(),
        "gated",
        "trap 'exit 0' TERM; touch gate-ready; while :; do sleep 1; done",
    );
    let _scheduler = start_scheduler(dir.path());
    wait_for(
        || dir.path().join("gate-ready").exists(),
        Duration::from_secs(5),
        "the trapped gate to start",
    );

    let output = run(dir.path(), &["stop"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    std::thread::sleep(Duration::from_millis(500));
    let logs = std::fs::read_dir(dir.path().join("data/automation-logs"))
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    assert!(
        !logs.iter().any(|name| {
            name.starts_with("gated-2")
                && name.ends_with(".jsonl")
                && !name.contains("-stopped")
                && !name.contains("-overlap")
                && !name.contains("-deferred")
        }),
        "the agent launched during scheduler shutdown: {logs:?}"
    );
}

#[cfg(unix)]
#[test]
fn stopping_an_old_scheduler_does_not_disrupt_a_replacement() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("data/automation-active")).unwrap();
    let mut replacement = Command::new("sleep").arg("30").spawn().unwrap();
    let mut replacement_job = Command::new("sleep").arg("30").spawn().unwrap();
    let pid_file = dir.path().join("data/automation-daemon.pid");
    let mut old_daemon = Command::new("sh")
        .arg("-c")
        .arg("trap 'echo \"$1\" > \"$2\"; exit 0' TERM; while :; do sleep 1; done")
        .arg("sh")
        .arg(replacement.id().to_string())
        .arg(&pid_file)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::fs::write(&pid_file, format!("{}\n", old_daemon.id())).unwrap();
    std::fs::write(
        dir.path().join("data/automation-active/replacement.pid"),
        format!(
            "{}\nscheduled\n{}\n",
            replacement.id(),
            replacement_job.id()
        ),
    )
    .unwrap();

    let output = run(dir.path(), &["stop"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&pid_file).unwrap().trim(),
        replacement.id().to_string(),
        "stop removed or replaced the replacement scheduler pid file"
    );
    assert!(
        process_alive(replacement_job.id()),
        "stop swept the replacement scheduler's active job"
    );

    let _ = old_daemon.kill();
    let _ = replacement.kill();
    let _ = replacement_job.kill();
    let _ = old_daemon.wait();
    let _ = replacement.wait();
    let _ = replacement_job.wait();
}

#[cfg(unix)]
#[test]
fn interrupting_a_foreground_scheduler_stops_running_gate_processes() {
    let dir = tempfile::tempdir().unwrap();
    add_gated_automation(
        dir.path(),
        "gated",
        "printf '%s' $$ > gate-shell.pid; sleep 20 & printf '%s' $! > gate-sleep.pid; wait",
    );
    let mut daemon = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("fake")
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .arg("automation")
        .arg("daemon")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    wait_for(
        || {
            std::fs::read_to_string(dir.path().join("gate-shell.pid"))
                .is_ok_and(|text| !text.is_empty())
                && std::fs::read_to_string(dir.path().join("gate-sleep.pid"))
                    .is_ok_and(|text| !text.is_empty())
        },
        Duration::from_secs(5),
        "the foreground scheduler gate process tree to start",
    );
    let shell_pid: u32 = std::fs::read_to_string(dir.path().join("gate-shell.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let sleep_pid: u32 = std::fs::read_to_string(dir.path().join("gate-sleep.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();

    let interrupted = Command::new("kill")
        .arg("-INT")
        .arg(daemon.id().to_string())
        .status()
        .unwrap()
        .success();
    assert!(interrupted);
    let exit_start = std::time::Instant::now();
    let status = loop {
        if let Some(status) = daemon.try_wait().unwrap() {
            break status;
        }
        assert!(
            exit_start.elapsed() < Duration::from_secs(5),
            "timed out waiting for the foreground scheduler to exit"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(
        status.success(),
        "scheduler exited unsuccessfully: {status}"
    );
    assert!(
        !dir.path().join("data/automation-daemon.pid").exists(),
        "scheduler did not remove its pid file"
    );
    wait_for(
        || !process_alive(shell_pid) && !process_alive(sleep_pid),
        Duration::from_secs(5),
        "the foreground gate process tree to stop",
    );
}

#[test]
fn a_live_workload_blocks_reacquisition_after_its_owner_exits() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        dir.path(),
        &[
            "add",
            "guarded",
            "summarize the repository",
            "--every",
            "1h",
            "--cwd",
            dir.path().to_str().unwrap(),
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut dead_owner = Command::new("true").spawn().unwrap();
    dead_owner.wait().unwrap();
    let mut workload = Command::new("sleep").arg("30").spawn().unwrap();
    let active_dir = dir.path().join("data/automation-active");
    std::fs::create_dir_all(&active_dir).unwrap();
    std::fs::write(
        active_dir.join("guarded.pid"),
        format!("{}\nscheduled\n{}\n", dead_owner.id(), workload.id()),
    )
    .unwrap();

    let output = run(dir.path(), &["run", "guarded"]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("automation is already running"),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let _ = workload.kill();
    let _ = workload.wait();
}

#[cfg(unix)]
#[test]
fn stopping_a_legacy_scheduler_cleans_only_its_legacy_jobs() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("data/automation-active")).unwrap();
    let mut replacement = Command::new("sleep").arg("30").spawn().unwrap();
    let mut replacement_job = Command::new("sleep").arg("30").spawn().unwrap();
    let pid_file = dir.path().join("data/automation-daemon.pid");
    let child_file = dir.path().join("legacy-child.pid");
    let legacy_marker = dir.path().join("data/automation-active/legacy.pid");
    let script = r#"setsid sh -c 'while :; do sleep 1; done' &
child=$!
printf '%s\n' "$child" > "$3"
printf '%s\nscheduled\n' "$child" > "$4"
trap 'printf "%s\n" "$1" > "$2"; exit 0' TERM
while :; do sleep 1; done
"#;
    let mut old_daemon = Command::new("sh")
        .arg("-c")
        .arg(script)
        .arg("sh")
        .arg(replacement.id().to_string())
        .arg(&pid_file)
        .arg(&child_file)
        .arg(&legacy_marker)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::fs::write(&pid_file, format!("{}\n", old_daemon.id())).unwrap();
    std::fs::write(
        dir.path().join("data/automation-active/replacement.pid"),
        format!(
            "{}\nscheduled\n{}\n",
            replacement.id(),
            replacement_job.id()
        ),
    )
    .unwrap();
    wait_for(
        || child_file.exists() && legacy_marker.exists(),
        Duration::from_secs(5),
        "the legacy child marker to be written",
    );
    let legacy_child: u32 = std::fs::read_to_string(&child_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(process_alive(legacy_child));

    let output = run(dir.path(), &["stop"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    wait_for(
        || !process_alive(legacy_child),
        Duration::from_secs(3),
        "the legacy child to stop",
    );
    assert!(
        !legacy_marker.exists(),
        "the legacy active marker was left behind"
    );
    assert!(
        process_alive(replacement_job.id()),
        "stop swept the replacement scheduler's active job"
    );

    let _ = old_daemon.kill();
    let _ = replacement.kill();
    let _ = replacement_job.kill();
    let _ = old_daemon.wait();
    let _ = replacement.wait();
    let _ = replacement_job.wait();
}

fn add_recurring_automation(dir: &Path, name: &str, disabled: bool) {
    let mut args = vec![
        "add",
        name,
        "summarize the repository",
        "--every",
        "1h",
        "--cwd",
        dir.to_str().unwrap(),
    ];
    if disabled {
        args.push("--disabled");
    }
    let output = run(dir, &args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn chained_automations_are_stored_and_cycles_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    add_recurring_automation(dir.path(), "first", true);

    let output = run(
        dir.path(),
        &[
            "add",
            "second",
            "inspect the first result",
            "--after",
            "first",
            "--cwd",
            dir.path().to_str().unwrap(),
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let json = automation_json(dir.path(), "second");
    assert_eq!(json["after"], "first");
    assert_eq!(json["every_seconds"], 0);
    let output = run(dir.path(), &["ls"]);
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("\tafter:first\t"), "{stdout}");
    assert!(stdout.contains("\t3600s\t"), "{stdout}");
    assert!(!stdout.contains("after:firsts"), "{stdout}");
    assert!(!stdout.contains("3600ss"), "{stdout}");

    let output = run(
        dir.path(),
        &[
            "add",
            "missing-parent",
            "inspect nothing",
            "--after",
            "missing",
            "--cwd",
            dir.path().to_str().unwrap(),
        ],
    );
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("automation not found: missing"));

    let output = run(dir.path(), &["remove", "first"]);
    assert!(output.status.success());
    let output = run(
        dir.path(),
        &[
            "add",
            "first",
            "close the cycle",
            "--after",
            "second",
            "--cwd",
            dir.path().to_str().unwrap(),
        ],
    );
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("automation cycle"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn the_scheduler_runs_a_chain_once_after_the_parent_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    add_recurring_automation(dir.path(), "parent", true);
    let output = run(
        dir.path(),
        &[
            "add",
            "child",
            "inspect the parent result",
            "--after",
            "parent",
            "--cwd",
            dir.path().to_str().unwrap(),
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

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
    assert_eq!(runs_count(dir.path(), "child"), 0);

    let output = run(dir.path(), &["run", "parent"]);
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    wait_for(
        || runs_count(dir.path(), "child") == 1,
        Duration::from_secs(8),
        "the chained automation to run",
    );
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(runs_count(dir.path(), "child"), 1);
}

#[test]
fn a_chain_trigger_survives_a_scheduler_restart() {
    let dir = tempfile::tempdir().unwrap();
    add_recurring_automation(dir.path(), "parent", true);
    let output = run(
        dir.path(),
        &[
            "add",
            "child",
            "inspect the parent result",
            "--after",
            "parent",
            "--cwd",
            dir.path().to_str().unwrap(),
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let output = run(dir.path(), &["run", "parent"]);
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(runs_count(dir.path(), "child"), 0);

    let output = run(dir.path(), &["start"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let _scheduler = SchedulerGuard { dir: dir.path() };
    wait_for(
        || runs_count(dir.path(), "child") == 1,
        Duration::from_secs(8),
        "the stored chain trigger to run after scheduler startup",
    );
}

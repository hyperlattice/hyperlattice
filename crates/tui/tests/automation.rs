#![cfg(unix)]

use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

fn hyperlattice(config: &Path, data: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hyperlattice"));
    command
        .arg("--engine")
        .arg("fake")
        .arg("--config-dir")
        .arg(config)
        .arg("--data-dir")
        .arg(data)
        .args(args);
    command
}

fn wait_for(mut condition: impl FnMut() -> bool, timeout: Duration, what: &str) {
    let deadline = Instant::now() + timeout;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_exit(child: &mut std::process::Child, timeout: Duration, stderr_path: &Path) -> ExitStatus {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!(
                "daemon did not exit; stderr={}",
                std::fs::read_to_string(stderr_path).unwrap_or_default()
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn pid_alive(pid: u32) -> bool {
    let Some(pid) = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    else {
        return false;
    };
    rustix::process::test_kill_process(pid).is_ok()
}

#[test]
fn interrupting_the_daemon_kills_an_isolated_gate_process_group() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("config");
    let data = temp.path().join("data");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    let ready = temp.path().join("gate-ready");
    let script = format!(
        "trap '' TERM; (trap '' TERM; exec sleep 30) & echo ready > '{}'; wait",
        ready.display()
    );
    let add = hyperlattice(
        &config,
        &data,
        &[
            "automation",
            "add",
            "gated",
            "never start",
            "--every",
            "1s",
            "--cwd",
            temp.path().to_str().unwrap(),
            "--gate",
            &script,
        ],
    )
    .output()
    .unwrap();
    assert!(
        add.status.success(),
        "add failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&add.stdout),
        String::from_utf8_lossy(&add.stderr)
    );

    let stdout_path = temp.path().join("daemon-stdout");
    let stderr_path = temp.path().join("daemon-stderr");
    let stdout = std::fs::File::create(&stdout_path).unwrap();
    let stderr = std::fs::File::create(&stderr_path).unwrap();
    let mut daemon = hyperlattice(&config, &data, &["automation", "daemon"])
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()
        .unwrap();
    let daemon_pid = daemon.id();
    let marker_path = data.join("automation-active/gated.pid");
    let mut gate_pid = None;
    wait_for(
        || {
            gate_pid = std::fs::read_to_string(&marker_path)
                .ok()
                .and_then(|text| text.lines().next()?.trim().parse::<u32>().ok())
                .filter(|pid| *pid != daemon_pid);
            gate_pid.is_some() && ready.exists()
        },
        Duration::from_secs(5),
        "the gate process marker",
    );
    let gate_pid = gate_pid.unwrap();
    assert!(pid_alive(gate_pid));

    let daemon_raw = rustix::process::Pid::from_raw(daemon_pid as i32).unwrap();
    rustix::process::kill_process(daemon_raw, rustix::process::Signal::INT).unwrap();
    let status = wait_exit(&mut daemon, Duration::from_secs(6), &stderr_path);
    assert!(
        status.success(),
        "daemon failed\nstdout:\n{}\nstderr:\n{}",
        std::fs::read_to_string(&stdout_path).unwrap_or_default(),
        std::fs::read_to_string(&stderr_path).unwrap_or_default()
    );
    assert!(!pid_alive(gate_pid));
    assert!(!marker_path.exists());
}

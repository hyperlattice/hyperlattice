use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn watch_once_runs_a_prompt_after_a_file_changes() {
    let dir = tempfile::tempdir().unwrap();
    let watched = dir.path().join("watched.txt");
    std::fs::write(&watched, "one").unwrap();
    let stdout = std::fs::File::create(dir.path().join("stdout")).unwrap();
    let stderr = std::fs::File::create(dir.path().join("stderr")).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("fake")
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .arg("watch")
        .arg(dir.path())
        .arg("summarize the change")
        .arg("--once")
        .arg("--json")
        .arg("--debounce-ms")
        .arg("20")
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    std::fs::OpenOptions::new()
        .append(true)
        .open(&watched)
        .unwrap()
        .write_all(b"two")
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!(
                "watch did not exit; stderr={}",
                std::fs::read_to_string(dir.path().join("stderr")).unwrap()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        status.success(),
        "stderr={}",
        std::fs::read_to_string(dir.path().join("stderr")).unwrap()
    );
    let stdout = std::fs::read_to_string(dir.path().join("stdout")).unwrap();
    assert!(stdout.contains("\"type\":\"result\""), "{stdout}");
    assert!(stdout.contains("\"success\":true"), "{stdout}");
}

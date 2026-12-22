use std::process::{Command, Output};
#[cfg(unix)]
use std::time::{Duration, Instant};

fn hyperlattice(home: &std::path::Path, args: &[&str]) -> Output {
    hyperlattice_env(home, args, &[])
}

fn hyperlattice_env(
    home: &std::path::Path,
    args: &[&str],
    envs: &[(&str, &std::path::Path)],
) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hyperlattice"));
    command.arg("--home").arg(home).args(args);
    for (name, value) in envs {
        command.env(name, value);
    }
    command.output().unwrap()
}

#[test]
fn nodes_config_init_validate_and_list_are_offline_safe() {
    let home = tempfile::tempdir().unwrap();
    let init = hyperlattice(home.path(), &["nodes", "init"]);
    assert!(
        init.status.success(),
        "nodes init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let config = home.path().join("nodes.toml");
    assert!(config.exists());
    let template = std::fs::read_to_string(&config).unwrap();
    assert!(template.contains("[discovery]"));
    assert!(!template.contains("HYPERLATTICE_BUILDER_MUX_TOKEN=\""));

    let validate = hyperlattice(home.path(), &["nodes", "validate", "--json"]);
    assert!(
        validate.status.success(),
        "nodes validate failed: {}",
        String::from_utf8_lossy(&validate.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&validate.stdout).unwrap();
    assert_eq!(report["valid"], true);
    assert_eq!(report["configured"], true);

    std::fs::write(
        &config,
        r##"
version = 1

[discovery]
tailscale = true
port = 7412
cache_seconds = 30
probe_timeout_ms = 750

[[nodes]]
name = "builder"
endpoint = "tcp://100.64.0.20:7412"
auth = "tailscale"
tags = ["linux", "gpu"]
repositories = ["hyperlattice/hyperlattice"]
providers = ["codex"]
max_concurrency = 4
"##,
    )
    .unwrap();
    let list = hyperlattice(home.path(), &["nodes", "ls", "--json"]);
    assert!(
        list.status.success(),
        "nodes ls failed: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(report["nodes"][0]["name"], "builder");
    assert_eq!(report["nodes"][0]["max_concurrency"], 4);
    assert_eq!(report["auth"][0], "tailscale");
    assert_eq!(report["discovery"]["probe_timeout_ms"], 750);

    std::fs::write(
        &config,
        r##"
[[nodes]]
name = "auto"
endpoint = "tcp://100.64.0.20:7412"
"##,
    )
    .unwrap();
    let invalid = hyperlattice(home.path(), &["nodes", "validate", "--json"]);
    assert!(!invalid.status.success());
    let report: serde_json::Value = serde_json::from_slice(&invalid.stdout).unwrap();
    assert_eq!(report["valid"], false);
    assert!(report["error"].as_str().unwrap().contains("reserved"));
}

#[test]
fn nodes_probe_reports_static_node_metadata_and_missing_token_env() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("nodes.toml"),
        r##"
version = 1

[discovery]
tailscale = false
probe_timeout_ms = 250

[[nodes]]
name = "builder"
endpoint = "tcp://127.0.0.1:9"
auth = "token-env"
token_env = "HL_TEST_MISSING_NODE_TOKEN"
tags = ["linux", "gpu"]
repositories = ["hyperlattice/hyperlattice"]
providers = ["codex"]
max_concurrency = 2
"##,
    )
    .unwrap();

    let nodes = hyperlattice(home.path(), &["nodes", "--json", "--no-autostart"]);
    assert!(
        nodes.status.success(),
        "nodes failed: {}",
        String::from_utf8_lossy(&nodes.stderr)
    );
    let rows: serde_json::Value = serde_json::from_slice(&nodes.stdout).unwrap();
    let builder = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "builder")
        .unwrap();
    assert_eq!(builder["source"], "static");
    assert_eq!(builder["auth_method"], "token-env");
    assert_eq!(builder["online"], false);
    assert!(
        builder["error"]
            .as_str()
            .unwrap()
            .contains("HL_TEST_MISSING_NODE_TOKEN")
    );
    assert_eq!(builder["declared"]["max_concurrency"], 2);
    assert_eq!(
        builder["declared"]["repositories"][0],
        "hyperlattice/hyperlattice"
    );

    let strict = hyperlattice(
        home.path(),
        &["nodes", "--no-autostart", "--strict", "--timeout", "250ms"],
    );
    assert!(!strict.status.success());
}

#[test]
#[cfg_attr(
    windows,
    ignore = "fakes `tailscale` with a shell script, and Windows only resolves tailscale.exe"
)]
fn tailscale_discovery_uses_cache_and_hides_unreachable_speculative_candidates() {
    let home = tempfile::tempdir().unwrap();
    let bin = home.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let count = home.path().join("tailscale-count");
    let script = format!(
        r#"#!/bin/sh
echo x >> '{}'
printf '%s' '{{"Peer":{{"key:1":{{"HostName":"gpu-box","DNSName":"gpu-box.tailnet.ts.net.","OS":"linux","Online":true,"TailscaleIPs":["100.64.0.20"],"Tags":["tag:gpu"]}}}}}}'
"#,
        count.display()
    );
    let tailscale = bin.join("tailscale");
    std::fs::write(&tailscale, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tailscale, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(
        home.path().join("nodes.toml"),
        r##"
version = 1

[discovery]
tailscale = true
port = 7411
cache_seconds = 30
probe_timeout_ms = 250
"##,
    )
    .unwrap();
    let path = std::ffi::OsString::from(format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    ));

    let args = ["nodes", "--json", "--no-autostart"];
    let first = hyperlattice_env(home.path(), &args, &[("PATH", std::path::Path::new(&path))]);
    assert!(
        first.status.success(),
        "first discovery probe failed: {}",
        String::from_utf8_lossy(&first.stderr)
    );
    let rows: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    let discovered = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["source"] == "discovered")
        .unwrap();
    assert_eq!(discovered["name"], "gpu-box.tailnet.ts.net");
    assert_eq!(discovered["auth_method"], "tailscale");
    assert_eq!(discovered["endpoint"], "tcp://100.64.0.20:7411");
    assert_eq!(discovered["online"], false);
    assert_eq!(std::fs::read_to_string(&count).unwrap().lines().count(), 1);

    let second = hyperlattice_env(home.path(), &args, &[("PATH", std::path::Path::new(&path))]);
    assert!(
        second.status.success(),
        "cached discovery probe failed: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&count).unwrap().lines().count(),
        1,
        "fresh discovery cache should avoid invoking tailscale again"
    );

    let table = hyperlattice_env(
        home.path(),
        &["nodes", "--no-autostart", "--timeout", "250ms"],
        &[("PATH", std::path::Path::new(&path))],
    );
    assert!(table.status.success());
    assert!(
        !String::from_utf8_lossy(&table.stdout).contains("gpu-box.tailnet.ts.net"),
        "unreachable speculative candidates should be hidden by default"
    );
    let all = hyperlattice_env(
        home.path(),
        &["nodes", "--no-autostart", "--timeout", "250ms", "--all"],
        &[("PATH", std::path::Path::new(&path))],
    );
    assert!(all.status.success());
    assert!(String::from_utf8_lossy(&all.stdout).contains("gpu-box.tailnet.ts.net"));
}

#[test]
fn nodes_watch_rejects_too_short_interval_before_probing() {
    let home = tempfile::tempdir().unwrap();
    let output = hyperlattice(
        home.path(),
        &["nodes", "--watch", "--interval", "1ms", "--no-autostart"],
    );
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("--interval must be at least 100ms"),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn nodes_watch_exits_with_q() {
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    use std::io::{Read as _, Write as _};
    use std::sync::mpsc;

    let home = tempfile::tempdir().unwrap();
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_hyperlattice"));
    command.arg("--home");
    command.arg(home.path());
    command.args([
        "nodes",
        "--watch",
        "--interval",
        "100ms",
        "--timeout",
        "50ms",
        "--no-autostart",
    ]);
    let mut child = pty.slave.spawn_command(command).unwrap();
    drop(pty.slave);
    let mut input = pty.master.take_writer().unwrap();
    let mut reader = pty.master.try_clone_reader().unwrap();
    let (sender, output) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        while let Ok(count) = reader.read(&mut buffer) {
            if count == 0 || sender.send(buffer[..count].to_vec()).is_err() {
                break;
            }
        }
    });

    let cache = home.path().join("node-cache.bin");
    let deadline = Instant::now() + Duration::from_secs(3);
    while !cache.exists() {
        assert!(Instant::now() < deadline, "watch did not probe nodes");
        std::thread::sleep(Duration::from_millis(10));
    }
    input.write_all(b"q").unwrap();
    input.flush().unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    let status = loop {
        match child.try_wait().unwrap() {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                child.kill().unwrap();
                panic!("watch did not exit after q");
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    };
    assert!(status.success());
    std::thread::sleep(Duration::from_millis(30));
    let mut raw = Vec::new();
    while let Ok(chunk) = output.try_recv() {
        raw.extend_from_slice(&chunk);
    }
    let stdout = String::from_utf8_lossy(&raw);
    let enter = stdout.find("\x1b[?1049h");
    let leave = stdout.find("\x1b[?1049l");
    assert!(
        enter.is_some(),
        "missing alternate-screen enter: {stdout:?}"
    );
    assert!(
        leave.is_some(),
        "missing alternate-screen leave: {stdout:?}"
    );
    assert!(
        enter < leave,
        "alternate screen left before use: {stdout:?}"
    );
}

#[cfg(unix)]
#[test]
fn nodes_watch_restores_the_alternate_screen_on_sigint() {
    let home = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--home")
        .arg(home.path())
        .args([
            "nodes",
            "--watch",
            "--interval",
            "100ms",
            "--timeout",
            "50ms",
            "--no-autostart",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let cache = home.path().join("node-cache.bin");
    let deadline = Instant::now() + Duration::from_secs(3);
    while !cache.exists() {
        assert!(Instant::now() < deadline, "watch did not probe nodes");
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(30));
    let interrupt = Command::new("kill")
        .arg("-INT")
        .arg(child.id().to_string())
        .status()
        .unwrap();
    assert!(interrupt.success());
    let deadline = Instant::now() + Duration::from_secs(3);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            child.kill().unwrap();
            panic!("watch did not exit after SIGINT");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "watch failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let enter = stdout.find("\x1b[?1049h");
    let leave = stdout.find("\x1b[?1049l");
    assert!(
        enter.is_some(),
        "missing alternate-screen enter: {stdout:?}"
    );
    assert!(
        leave.is_some(),
        "missing alternate-screen restore: {stdout:?}"
    );
    assert!(enter < leave);
}

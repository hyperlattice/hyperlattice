use std::process::{Command, Output};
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
fn nodes_and_daemon_status_report_the_local_node() {
    let home = tempfile::tempdir().unwrap();
    let mut daemon = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--home")
        .arg(home.path())
        .args([
            "daemon",
            "mux",
            "run",
            "--node-name",
            "integration-mac",
            "--node-tag",
            "macos",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let server_file = home.path().join("mux/server.json");
    let deadline = Instant::now() + Duration::from_secs(8);
    while !server_file.exists() {
        assert!(Instant::now() < deadline, "daemon did not start");
        std::thread::sleep(Duration::from_millis(25));
    }

    let nodes = hyperlattice(home.path(), &["nodes", "--json", "--no-autostart"]);
    assert!(
        nodes.status.success(),
        "nodes failed: {}",
        String::from_utf8_lossy(&nodes.stderr)
    );
    let rows: serde_json::Value = serde_json::from_slice(&nodes.stdout).unwrap();
    let local = &rows[0];
    assert_eq!(local["online"], true);
    assert_eq!(local["node"]["name"], "integration-mac");
    assert_eq!(local["node"]["os"], std::env::consts::OS);
    assert_eq!(local["node"]["arch"], std::env::consts::ARCH);
    assert!(
        local["node"]["tags"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tag| tag == "macos")
    );
    assert!(local["memory_bytes"].as_u64().unwrap() > 0);

    let status = hyperlattice(home.path(), &["daemon", "mux", "status", "--json"]);
    assert!(
        status.status.success(),
        "daemon status failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(report["server"]["node"]["name"], "integration-mac");
    assert_eq!(
        report["platform"],
        format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH)
    );

    let server: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&server_file).unwrap()).unwrap();
    let endpoint = server["endpoint"].as_str().unwrap();
    let token = server["token"].as_str().unwrap();
    let add = hyperlattice(
        home.path(),
        &["hosts", "add", "builder", endpoint, "--token", token],
    );
    assert!(
        add.status.success(),
        "hosts add failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let nodes = hyperlattice(home.path(), &["nodes", "--json", "--no-autostart"]);
    assert!(
        nodes.status.success(),
        "nodes with tcp host failed: {}",
        String::from_utf8_lossy(&nodes.stderr)
    );
    let rows: serde_json::Value = serde_json::from_slice(&nodes.stdout).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["name"], "local");
    assert_eq!(rows[0]["aliases"], serde_json::json!(["builder"]));
    assert_eq!(rows[0]["online"], true);
    assert_eq!(rows[0]["node"]["name"], "integration-mac");
    let list = hyperlattice(home.path(), &["hosts", "ls", "--json"]);
    assert!(list.status.success());
    assert!(!String::from_utf8_lossy(&list.stdout).contains(token));
    let public: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(public[0]["token_configured"], true);
    assert_eq!(public[0]["tailscale_auth"], false);

    let plan = hyperlattice(home.path(), &["nodes", "plan", "--json"]);
    assert!(
        plan.status.success(),
        "nodes plan failed: {}",
        String::from_utf8_lossy(&plan.stderr)
    );
    let plan_json: serde_json::Value = serde_json::from_slice(&plan.stdout).unwrap();
    assert_eq!(plan_json["selected"], "builder");
    assert_eq!(plan_json["rows"][0]["name"], "builder");
    assert_eq!(plan_json["rows"][0]["result"], "selected");
    assert_eq!(plan_json["rows"][0]["selected"], true);

    let new = hyperlattice(home.path(), &["mux", "new", "global-federation"]);
    assert!(
        new.status.success(),
        "mux new failed: {}",
        String::from_utf8_lossy(&new.stderr)
    );
    let sessions = hyperlattice(
        home.path(),
        &["hosts", "sessions", "--json", "--no-autostart"],
    );
    assert!(
        sessions.status.success(),
        "hosts sessions failed: {}",
        String::from_utf8_lossy(&sessions.stderr)
    );
    let rows: serde_json::Value = serde_json::from_slice(&sessions.stdout).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["node"]["name"], "integration-mac");
    assert_eq!(rows[0]["aliases"][0], "builder");
    assert!(
        rows[0]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|session| session["label"] == "global-federation")
    );

    let doctor = hyperlattice(home.path(), &["daemon", "mux", "doctor", "--json"]);
    assert!(
        doctor.status.success(),
        "daemon doctor failed: {}",
        String::from_utf8_lossy(&doctor.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&doctor.stdout).unwrap();
    assert_eq!(report["ok"], true);
    assert_eq!(report["failures"], 0);
    assert!(
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|check| check["name"] == "node advertisement" && check["status"] == "pass")
    );

    std::fs::write(home.path().join("daemon.log"), "one\ntwo\nthree\n").unwrap();
    let logs = hyperlattice(home.path(), &["daemon", "mux", "logs", "--lines", "2"]);
    assert!(logs.status.success());
    let text = String::from_utf8_lossy(&logs.stdout);
    assert!(text.contains("two"));
    assert!(text.contains("three"));
    assert!(!text.contains("one"));

    std::fs::write(
        home.path().join("nodes.toml"),
        format!(
            r##"
version = 1

[[nodes]]
name = "capped-builder"
endpoint = "{endpoint}"
auth = "token-env"
token_env = "HL_TEST_PLAN_TOKEN"
max_concurrency = 4
"##
        ),
    )
    .unwrap();
    let capped_plan = hyperlattice_env(
        home.path(),
        &["nodes", "plan", "--json"],
        &[("HL_TEST_PLAN_TOKEN", std::path::Path::new(token))],
    );
    assert!(
        capped_plan.status.success(),
        "capped nodes plan failed: {}",
        String::from_utf8_lossy(&capped_plan.stderr)
    );
    let plan_json: serde_json::Value = serde_json::from_slice(&capped_plan.stdout).unwrap();
    assert_eq!(plan_json["selected"], "capped-builder");
    assert_eq!(plan_json["rows"][0]["result"], "selected");
    assert_eq!(plan_json["rows"][0]["max_concurrency"], 4);
    std::fs::remove_file(home.path().join("nodes.toml")).unwrap();

    daemon.kill().unwrap();
    let _ = daemon.wait();

    let cached = hyperlattice(home.path(), &["nodes", "--cached", "--json"]);
    assert!(
        cached.status.success(),
        "cached nodes failed: {}",
        String::from_utf8_lossy(&cached.stderr)
    );
    let rows: serde_json::Value = serde_json::from_slice(&cached.stdout).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["cached"], true);
    assert_eq!(rows[0]["node"]["name"], "integration-mac");
    assert!(rows[0]["probed_at"].is_string());

    let offline_sessions = hyperlattice(
        home.path(),
        &["hosts", "sessions", "--json", "--no-autostart"],
    );
    assert!(
        offline_sessions.status.success(),
        "offline federated session probe failed: {}",
        String::from_utf8_lossy(&offline_sessions.stderr)
    );

    let cached_sessions = hyperlattice(home.path(), &["hosts", "sessions", "--cached", "--json"]);
    assert!(
        cached_sessions.status.success(),
        "cached federated sessions failed: {}",
        String::from_utf8_lossy(&cached_sessions.stderr)
    );
    let rows: serde_json::Value = serde_json::from_slice(&cached_sessions.stdout).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["cached"], true);
    assert_eq!(rows[0]["node"]["name"], "integration-mac");
    assert!(
        rows[0]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|session| session["label"] == "global-federation")
    );
}

fn blackholed_tcp_endpoint() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept() {
            held.push(stream);
        }
    });
    format!("tcp://127.0.0.1:{port}")
}

#[test]
fn nodes_plan_reaches_a_healthy_host_behind_a_blackholed_probe_wave() {
    let home = tempfile::tempdir().unwrap();
    let mut daemon = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--home")
        .arg(home.path())
        .args(["daemon", "mux", "run", "--node-name", "late-builder"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let server_file = home.path().join("mux/server.json");
    let deadline = Instant::now() + Duration::from_secs(8);
    while !server_file.exists() {
        assert!(Instant::now() < deadline, "daemon did not start");
        std::thread::sleep(Duration::from_millis(25));
    }
    let server: serde_json::Value =
        serde_json::from_slice(&std::fs::read(server_file).unwrap()).unwrap();
    let endpoint = server["endpoint"].as_str().unwrap();
    let token = server["token"].as_str().unwrap();
    let add = hyperlattice(
        home.path(),
        &["hosts", "add", "late-builder", endpoint, "--token", token],
    );
    assert!(
        add.status.success(),
        "hosts add failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );

    let mut config = String::from("version = 1\n");
    for index in 0..32 {
        config.push_str(&format!(
            r#"
[[nodes]]
name = "blackhole-{index:02}"
endpoint = "{}"
auth = "token-env"
token_env = "HL_TEST_BLACKHOLE_TOKEN"
"#,
            blackholed_tcp_endpoint()
        ));
    }
    std::fs::write(home.path().join("nodes.toml"), config).unwrap();

    let plan = hyperlattice_env(
        home.path(),
        &["nodes", "plan", "--json"],
        &[("HL_TEST_BLACKHOLE_TOKEN", std::path::Path::new("unused"))],
    );
    daemon.kill().unwrap();
    let _ = daemon.wait();
    assert!(
        plan.status.success(),
        "nodes plan failed: {}",
        String::from_utf8_lossy(&plan.stderr)
    );
    let plan_json: serde_json::Value = serde_json::from_slice(&plan.stdout).unwrap();
    assert_eq!(plan_json["selected"], "late-builder");
    let rows = plan_json["rows"].as_array().unwrap();
    assert!(
        rows.iter()
            .any(|row| row["name"] == "late-builder" && row["result"] == "selected"),
        "missing selected late-builder row: {plan_json}"
    );
    assert!(
        rows.iter()
            .any(|row| row["name"] == "blackhole-00" && row["result"] == "timeout"),
        "blackholed first wave should be reported as timed out: {plan_json}"
    );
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

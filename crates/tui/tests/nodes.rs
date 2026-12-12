use std::process::{Command, Output};
use std::time::{Duration, Instant};

fn hyperlattice(home: &std::path::Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hyperlattice"));
    command.arg("--home").arg(home).args(args);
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

    let status = hyperlattice(home.path(), &["daemon", "status", "--json"]);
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

    let doctor = hyperlattice(home.path(), &["daemon", "doctor", "--json"]);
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
    let logs = hyperlattice(home.path(), &["daemon", "logs", "--lines", "2"]);
    assert!(logs.status.success());
    let text = String::from_utf8_lossy(&logs.stdout);
    assert!(text.contains("two"));
    assert!(text.contains("three"));
    assert!(!text.contains("one"));

    std::fs::write(
        home.path().join("nodes.toml"),
        r#"
version = 1
[discovery]
tailscale = true
online_only = true
port = 7411
cache_seconds = 60
probe_timeout_ms = 1000
"#,
    )
    .unwrap();
    let discovery_peers = vec![hyperlattice::hosts::TailscaleDiscoveryPeer {
        registry_name: "fake-candidate".into(),
        os: Some("linux".into()),
        online: true,
        preferred_ip: Some("127.0.0.2".into()),
    }];
    std::fs::write(
        home.path().join("tailscale-discovery-cache.bin"),
        hyperlattice::hosts::encode_tailscale_discovery_cache(
            chrono::Utc::now(),
            &discovery_peers,
            None,
        ),
    )
    .unwrap();
    let strict = hyperlattice(
        home.path(),
        &["nodes", "--strict", "--no-autostart", "--timeout", "200ms"],
    );
    assert!(
        strict.status.success(),
        "strict nodes failed: {}",
        String::from_utf8_lossy(&strict.stderr)
    );
    let table = String::from_utf8_lossy(&strict.stdout);
    assert!(!table.contains("fake-candidate"));
    assert!(table.contains("1 unavailable speculative Tailscale candidate hidden"));
    let all = hyperlattice(
        home.path(),
        &[
            "nodes",
            "--all",
            "--strict",
            "--no-autostart",
            "--timeout",
            "200ms",
        ],
    );
    assert!(
        all.status.success(),
        "strict nodes --all failed: {}",
        String::from_utf8_lossy(&all.stderr)
    );
    assert!(String::from_utf8_lossy(&all.stdout).contains("fake-candidate"));
    let json = hyperlattice(
        home.path(),
        &["nodes", "--json", "--no-autostart", "--timeout", "200ms"],
    );
    assert!(json.status.success());
    let rows: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .any(|row| row["name"] == "fake-candidate" && row["online"] == false)
    );

    std::fs::remove_file(home.path().join("nodes.toml")).unwrap();
    std::fs::remove_file(home.path().join("tailscale-discovery-cache.bin")).unwrap();
    let refresh = hyperlattice(home.path(), &["nodes", "--json", "--no-autostart"]);
    assert!(
        refresh.status.success(),
        "node cache refresh failed: {}",
        String::from_utf8_lossy(&refresh.stderr)
    );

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

    let init = hyperlattice(home.path(), &["nodes", "init"]);
    assert!(
        init.status.success(),
        "nodes init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let validate = hyperlattice(home.path(), &["nodes", "validate", "--json"]);
    assert!(
        validate.status.success(),
        "nodes validate failed: {}",
        String::from_utf8_lossy(&validate.stderr)
    );
    let validation: serde_json::Value = serde_json::from_slice(&validate.stdout).unwrap();
    assert_eq!(validation["valid"], true);
    assert_eq!(validation["configured"], true);
    assert_eq!(validation["discovery"]["cache_seconds"], 15);

    std::fs::write(
        home.path().join("nodes.toml"),
        "[[nodes]]\nname = \"bad\"\nendpoint = \"tcp://198.51.100.2:7411\"\n",
    )
    .unwrap();
    let invalid = hyperlattice(home.path(), &["nodes", "validate", "--json"]);
    assert!(!invalid.status.success());
    let validation: serde_json::Value = serde_json::from_slice(&invalid.stdout).unwrap();
    assert_eq!(validation["valid"], false);
    assert!(validation["error"].as_str().unwrap().contains("needs auth"));
}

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
    assert_eq!(rows.as_array().unwrap().len(), 2);
    assert_eq!(rows[1]["name"], "builder");
    assert_eq!(rows[1]["online"], true);
    assert_eq!(rows[1]["node"]["name"], "integration-mac");
    let list = hyperlattice(home.path(), &["hosts", "ls", "--json"]);
    assert!(list.status.success());
    assert!(!String::from_utf8_lossy(&list.stdout).contains(token));
    let public: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(public[0]["token_configured"], true);

    daemon.kill().unwrap();
    let _ = daemon.wait();

    let cached = hyperlattice(home.path(), &["nodes", "--cached", "--json"]);
    assert!(
        cached.status.success(),
        "cached nodes failed: {}",
        String::from_utf8_lossy(&cached.stderr)
    );
    let rows: serde_json::Value = serde_json::from_slice(&cached.stdout).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 2);
    assert_eq!(rows[0]["cached"], true);
    assert_eq!(rows[0]["node"]["name"], "integration-mac");
    assert!(rows[0]["probed_at"].is_string());
}

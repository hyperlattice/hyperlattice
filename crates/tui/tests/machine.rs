use std::process::{Command, Output};
use std::time::{Duration, Instant};

fn machine(home: &std::path::Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--home")
        .arg(home)
        .arg("machine")
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap()
}

fn json(output: &Output) -> serde_json::Value {
    assert!(
        output.status.success(),
        "command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn stderr(output: &Output) -> String {
    assert!(!output.status.success(), "command unexpectedly succeeded");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn closed_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

#[test]
fn add_list_rename_disable_enable_remove() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();

    let added = json(&machine(
        home,
        &[
            "add",
            "roy@workbox:2222",
            "--label",
            "Build machine",
            "--no-verify",
            "--json",
        ],
    ));
    assert_eq!(added["action"], "added");
    assert_eq!(added["name"], "workbox");
    assert_eq!(added["label"], "Build machine");
    assert_eq!(added["endpoint"], "ssh://roy@workbox:2222");
    assert_eq!(added["transport"], "ssh");
    assert_eq!(added["enabled"], true);

    let plain = machine(home, &["add", "ssh://devbox", "--no-verify"]);
    assert!(plain.status.success());
    assert_eq!(
        String::from_utf8_lossy(&plain.stdout).trim(),
        "added devbox"
    );

    let duplicate_label = stderr(&machine(
        home,
        &["add", "third", "--label", "Build machine", "--no-verify"],
    ));
    assert!(
        duplicate_label.contains("already used by workbox"),
        "{duplicate_label}"
    );

    let listed = json(&machine(home, &["list", "--json"]));
    assert_eq!(
        listed,
        serde_json::json!([
            {
                "name": "devbox",
                "label": "devbox",
                "endpoint": "ssh://devbox",
                "transport": "ssh",
                "enabled": true,
            },
            {
                "name": "workbox",
                "label": "Build machine",
                "endpoint": "ssh://roy@workbox:2222",
                "transport": "ssh",
                "enabled": true,
            },
        ])
    );

    let renamed = json(&machine(
        home,
        &["rename", "Build machine", "--label", "Lab", "--json"],
    ));
    assert_eq!(renamed["action"], "renamed");
    assert_eq!(renamed["name"], "workbox");
    assert_eq!(renamed["label"], "Lab");
    let taken = stderr(&machine(home, &["rename", "devbox", "--label", "Lab"]));
    assert!(taken.contains("already used by workbox"), "{taken}");

    let disabled = json(&machine(home, &["disable", "Lab", "--json"]));
    assert_eq!(disabled["action"], "disabled");
    assert_eq!(disabled["name"], "workbox");
    assert_eq!(disabled["enabled"], false);
    let listed = json(&machine(home, &["list", "--json"]));
    assert_eq!(listed[1]["enabled"], false);
    assert_eq!(listed[1]["label"], "Lab");
    let text = machine(home, &["list"]);
    assert!(
        String::from_utf8_lossy(&text.stdout)
            .contains("Lab\tworkbox\tssh://roy@workbox:2222\tssh\tno")
    );

    let enabled = json(&machine(home, &["enable", "workbox", "--json"]));
    assert_eq!(enabled["action"], "enabled");
    assert_eq!(enabled["enabled"], true);
    assert_eq!(enabled["label"], "Lab");

    let unknown = stderr(&machine(home, &["disable", "nope"]));
    assert!(unknown.contains("unknown machine: nope"), "{unknown}");
    let wrong_case = stderr(&machine(home, &["remove", "lab"]));
    assert!(wrong_case.contains("unknown machine: lab"), "{wrong_case}");

    let removed = json(&machine(home, &["remove", "Lab", "--json"]));
    assert_eq!(removed["action"], "removed");
    assert_eq!(removed["name"], "workbox");
    let listed = json(&machine(home, &["list", "--json"]));
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["name"], "devbox");
    let gone = stderr(&machine(home, &["remove", "Lab"]));
    assert!(gone.contains("unknown machine: Lab"), "{gone}");
}

#[test]
fn add_without_no_verify_does_not_save_an_unreachable_machine() {
    let home = tempfile::tempdir().unwrap();
    let target = format!("tcp://127.0.0.1:{}", closed_port());
    let failed = stderr(&machine(
        home.path(),
        &["add", &target, "--tailscale", "--timeout", "5s"],
    ));
    assert!(failed.contains("nothing was saved"), "{failed}");
    let listed = json(&machine(home.path(), &["list", "--json"]));
    assert_eq!(listed, serde_json::json!([]));
}

#[test]
fn status_reports_unreachable_machines_without_hanging() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let tcp = format!("tcp://127.0.0.1:{}", closed_port());
    let ssh = format!("ssh://127.0.0.1:{}", closed_port());
    json(&machine(
        home,
        &[
            "add",
            &tcp,
            "--tailscale",
            "--name",
            "closed-tcp",
            "--no-verify",
            "--json",
        ],
    ));
    json(&machine(
        home,
        &["add", &ssh, "--name", "closed-ssh", "--no-verify", "--json"],
    ));
    json(&machine(home, &["disable", "closed-ssh", "--json"]));

    let started = Instant::now();
    let statuses = json(&machine(home, &["status", "--json", "--timeout", "4s"]));
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "status took {:?}",
        started.elapsed()
    );
    let statuses = statuses.as_array().unwrap();
    assert_eq!(statuses.len(), 2);
    assert_eq!(statuses[0]["name"], "closed-ssh");
    assert_eq!(statuses[0]["enabled"], false);
    assert_eq!(statuses[1]["name"], "closed-tcp");
    assert_eq!(statuses[1]["transport"], "tailscale");
    for status in statuses {
        let state = status["state"].as_str().unwrap();
        assert!(matches!(state, "offline" | "error"), "{status}");
        assert_eq!(status["reachable"], false);
        assert!(!status["error"].as_str().unwrap().is_empty(), "{status}");
    }

    let one = json(&machine(
        home,
        &["status", "closed-tcp", "--json", "--timeout", "4s"],
    ));
    assert_eq!(one.as_array().unwrap().len(), 1);
    assert_eq!(one[0]["name"], "closed-tcp");

    let unknown = stderr(&machine(home, &["status", "nope", "--json"]));
    assert!(unknown.contains("unknown machine: nope"), "{unknown}");
    let disabled = stderr(&machine(home, &["reconnect", "closed-ssh"]));
    assert!(
        disabled.contains("machine closed-ssh is disabled"),
        "{disabled}"
    );
}

fn hyperlattice(home: &std::path::Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hyperlattice"));
    command
        .arg("--home")
        .arg(home)
        .env_remove("HYPERLATTICE_MUX_ENDPOINT")
        .env_remove("HYPERLATTICE_MUX_TOKEN")
        .env_remove("HL_MUX_PANE")
        .stdin(std::process::Stdio::null());
    command
}

fn on_machine(home: &std::path::Path, selector: &str, args: &[&str]) -> Output {
    hyperlattice(home)
        .args(["--machine", selector])
        .args(args)
        .output()
        .unwrap()
}

fn server_file(home: &std::path::Path) -> std::path::PathBuf {
    home.join("mux").join("server.json")
}

#[test]
fn machine_flag_rejects_bad_selectors_and_unforwarded_commands() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    json(&machine(
        home,
        &[
            "add",
            "roy@workbox:2222",
            "--label",
            "Build machine",
            "--no-verify",
            "--json",
        ],
    ));
    json(&machine(
        home,
        &["add", "ssh://devbox", "--no-verify", "--json"],
    ));
    json(&machine(home, &["disable", "devbox", "--json"]));

    let unknown = stderr(&on_machine(home, "nope", &["mux", "agent", "list"]));
    assert!(unknown.contains("unknown machine: nope"), "{unknown}");
    let wrong_case = stderr(&on_machine(
        home,
        "build machine",
        &["mux", "agent", "list"],
    ));
    assert!(
        wrong_case.contains("unknown machine: build machine"),
        "{wrong_case}"
    );
    let disabled = stderr(&on_machine(home, "devbox", &["mux", "agent", "list"]));
    assert!(
        disabled.contains("machine devbox is disabled"),
        "{disabled}"
    );

    let not_mux = stderr(&on_machine(home, "Build machine", &["machine", "list"]));
    assert!(
        not_mux.contains("--machine only applies to `hyperlattice mux`"),
        "{not_mux}"
    );
    let not_mux = stderr(&on_machine(home, "Build machine", &["hosts", "ls"]));
    assert!(
        not_mux.contains("--machine only applies to `hyperlattice mux`"),
        "{not_mux}"
    );
    let lifecycle = stderr(&on_machine(
        home,
        "Build machine",
        &["mux", "server", "start"],
    ));
    assert!(
        lifecycle.contains("--machine does not forward `mux server start`"),
        "{lifecycle}"
    );
    let conflict = stderr(&on_machine(
        home,
        "Build machine",
        &["mux", "--host", "workbox", "agent", "list"],
    ));
    assert!(
        conflict.contains("--machine cannot be combined with --host"),
        "{conflict}"
    );
    let conflict = stderr(&on_machine(
        home,
        "Build machine",
        &[
            "mux",
            "--server",
            "tcp://127.0.0.1:1",
            "--token",
            "secret",
            "agent",
            "list",
        ],
    ));
    assert!(
        conflict.contains("--machine cannot be combined with --server, --token"),
        "{conflict}"
    );
    let leaked_pane = stderr(
        &hyperlattice(home)
            .env("HL_MUX_PANE", "local-pane")
            .args(["--machine", "Build machine", "mux", "agent", "start", "a"])
            .args(["--kind", "codex", "--pane", "p"])
            .output()
            .unwrap(),
    );
    assert!(
        leaked_pane.contains("explicit --report-to"),
        "{leaked_pane}"
    );

    assert!(
        !server_file(home).exists(),
        "a local mux server was started"
    );
}

#[test]
fn machine_flag_reports_an_unreachable_machine_without_starting_a_local_server() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let tcp = format!("tcp://127.0.0.1:{}", closed_port());
    json(&machine(
        home,
        &[
            "add",
            &tcp,
            "--tailscale",
            "--name",
            "closed-tcp",
            "--label",
            "Closed box",
            "--no-verify",
            "--json",
        ],
    ));

    let started = Instant::now();
    let failed = stderr(&on_machine(home, "Closed box", &["mux", "agent", "list"]));
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "took {:?}",
        started.elapsed()
    );
    assert!(
        failed.contains("machine \"Closed box\" (closed-tcp) is offline")
            || failed.contains("machine \"Closed box\" (closed-tcp) is error"),
        "{failed}"
    );
    let by_name = stderr(&on_machine(home, "closed-tcp", &["mux", "ls"]));
    assert!(
        by_name.contains("machine \"Closed box\" (closed-tcp) is "),
        "{by_name}"
    );
    assert!(
        !server_file(home).exists(),
        "a local mux server was started"
    );
}

#[test]
fn machine_flag_routes_mux_commands_to_a_saved_tcp_machine() {
    let remote = tempfile::tempdir().unwrap();
    let remote = remote.path();
    let local = tempfile::tempdir().unwrap();
    let local = local.path();

    let mut server = hyperlattice(remote)
        .args(["mux", "server", "run"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let started = Instant::now();
    let info = loop {
        if let Ok(text) = std::fs::read_to_string(server_file(remote))
            && let Ok(info) = serde_json::from_str::<serde_json::Value>(&text)
        {
            break info;
        }
        if started.elapsed() > Duration::from_secs(20) {
            let _ = server.kill();
            panic!("mux server did not start");
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let endpoint = info["endpoint"].as_str().unwrap().to_owned();
    let token = info["token"].as_str().unwrap().to_owned();

    let result = std::panic::catch_unwind(|| {
        let added = hyperlattice(local)
            .args(["hosts", "add", "loop", &endpoint, "--token", &token])
            .output()
            .unwrap();
        assert!(
            added.status.success(),
            "{}",
            String::from_utf8_lossy(&added.stderr)
        );
        json(&machine(
            local,
            &["rename", "loop", "--label", "Loop box", "--json"],
        ));

        for selector in ["Loop box", "loop"] {
            let agents = json(&on_machine(local, selector, &["mux", "agent", "list"]));
            assert!(agents.is_array(), "{agents}");
        }
        let status = json(&on_machine(
            local,
            "Loop box",
            &["mux", "server", "status", "--json"],
        ));
        assert_eq!(status["endpoint"], endpoint.as_str());
        assert_eq!(status["pid"], info["pid"]);
        let sessions = json(&on_machine(local, "Loop box", &["mux", "ls", "--json"]));
        assert!(sessions.is_array() || sessions.is_object(), "{sessions}");

        let missing = stderr(&on_machine(
            local,
            "Loop box",
            &["mux", "agent", "get", "no-such-agent"],
        ));
        assert!(!missing.contains("machine \"Loop box\""), "{missing}");

        assert!(
            !server_file(local).exists(),
            "a local mux server was started"
        );
        let stopped = on_machine(local, "Loop box", &["mux", "server", "stop"]);
        assert!(
            stopped.status.success(),
            "{}",
            String::from_utf8_lossy(&stopped.stderr)
        );
    });

    let _ = hyperlattice(remote)
        .args(["mux", "server", "stop"])
        .output();
    let stopped = Instant::now();
    while server.try_wait().unwrap().is_none() {
        if stopped.elapsed() > Duration::from_secs(10) {
            let _ = server.kill();
            let _ = server.wait();
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }

    let offline = stderr(&on_machine(local, "Loop box", &["mux", "agent", "list"]));
    assert!(
        offline.contains("machine \"Loop box\" (loop) is offline")
            || offline.contains("machine \"Loop box\" (loop) is error"),
        "{offline}"
    );
    assert!(
        !server_file(local).exists(),
        "a local mux server was started"
    );
}

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write as _};
use std::process::{Command, Stdio};

fn request(id: u64, method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
}

fn tool(id: u64, name: &str, arguments: Value) -> Value {
    request(
        id,
        "tools/call",
        json!({ "name": name, "arguments": arguments }),
    )
}

fn structured(response: &Value) -> Value {
    serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

fn write_request(child: &mut std::process::Child, request: &Value) {
    writeln!(
        child.stdin.as_mut().unwrap(),
        "{}",
        serde_json::to_string(request).unwrap()
    )
    .unwrap();
    child.stdin.as_mut().unwrap().flush().unwrap();
}

fn read_response(stdout: &mut BufReader<std::process::ChildStdout>) -> Option<Value> {
    let mut line = String::new();
    if stdout.read_line(&mut line).unwrap() == 0 {
        return None;
    }
    Some(serde_json::from_str(&line).unwrap())
}

#[test]
fn mcp_server_controls_a_structured_worker() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    let mut child = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("fake")
        .arg("--home")
        .arg(home)
        .arg("mcp-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let requests = [
        request(1, "initialize", json!({ "protocolVersion": "2025-06-18" })),
        request(2, "tools/list", json!({})),
        tool(3, "orchestrate_init", json!({ "name": "mcp-test" })),
        tool(
            4,
            "orchestrate_spawn",
            json!({ "label": "worker-a", "provider": "claude", "prompt": "test the orchestrator" }),
        ),
        tool(
            5,
            "orchestrate_wait",
            json!({ "labels": ["worker-a"], "timeout": "20s" }),
        ),
        tool(
            6,
            "orchestrate_read",
            json!({ "label": "worker-a", "tail": 120 }),
        ),
        tool(7, "orchestrate_events", json!({ "tail": 100 })),
        tool(8, "orchestrate_events", json!({ "tail": 20, "since": 1 })),
        tool(9, "missing_tool", json!({})),
    ];
    for request in &requests[..5] {
        write_request(&mut child, request);
    }
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut responses = Vec::new();
    while !responses.iter().any(|response: &Value| response["id"] == 5) {
        responses.push(read_response(&mut stdout).unwrap());
    }
    for request in &requests[5..] {
        write_request(&mut child, request);
    }
    while !responses.iter().any(|response: &Value| response["id"] == 8) {
        responses.push(read_response(&mut stdout).unwrap());
    }
    let incremental_cursor = structured(
        responses
            .iter()
            .find(|response| response["id"] == 8)
            .unwrap(),
    )["cursor"]
        .clone();
    write_request(
        &mut child,
        &tool(
            10,
            "orchestrate_events",
            json!({ "tail": 20, "cursor": incremental_cursor }),
        ),
    );
    drop(child.stdin.take());
    while let Some(response) = read_response(&mut stdout) {
        responses.push(response);
    }
    assert!(child.wait().unwrap().success());
    assert_eq!(responses.len(), 10);
    let by_id = |id: u64| {
        responses
            .iter()
            .find(|response| response["id"] == id)
            .unwrap()
    };
    assert_eq!(by_id(1)["result"]["serverInfo"]["name"], "hyperlattice");
    assert!(
        by_id(2)["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "orchestrate_spawn")
    );
    assert_eq!(structured(by_id(3))["name"], "mcp-test");
    assert_eq!(structured(by_id(4))["label"], "worker-a");
    assert_eq!(structured(by_id(4))["driver"]["provider"], "claude");
    assert!(
        structured(by_id(4))["driver"]["account"]
            .as_str()
            .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok()),
        "{}",
        structured(by_id(4))
    );
    assert_eq!(structured(by_id(5))["workers"][0]["status"], "done");
    assert!(
        structured(by_id(6))["text"]
            .as_str()
            .unwrap()
            .contains("token refresh"),
        "{}",
        by_id(6)
    );
    assert!(
        structured(by_id(7))["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["event"]["event"] == "worker_completed"),
        "{}",
        by_id(7)
    );
    let incremental = structured(by_id(8));
    assert!(incremental["next_since"].as_u64().unwrap() > 1);
    assert_eq!(incremental["has_more"], true);
    assert_eq!(incremental["cursor"]["sequence"], incremental["next_since"]);
    assert!(incremental["cursor"]["run"].as_str().unwrap().len() > 8);
    assert!(
        incremental["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|event| event["sequence"].as_u64().unwrap() > 1)
    );
    assert!(incremental["cursor"]["offset"].as_u64().is_some());
    let resumed = structured(by_id(10));
    assert!(
        resumed["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|event| event["sequence"].as_u64().unwrap()
                > incremental["next_since"].as_u64().unwrap()),
        "{}",
        resumed
    );
    assert!(
        resumed["cursor"]["offset"].as_u64().unwrap()
            >= incremental["cursor"]["offset"].as_u64().unwrap()
    );
    assert_eq!(by_id(9)["result"]["isError"], true);
}

#[cfg(unix)]
#[test]
fn mcp_server_controls_a_clean_exit_pty_worker() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    let mut child = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("fake")
        .arg("--home")
        .arg(home)
        .arg("mcp-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let requests = [
        tool(1, "orchestrate_init", json!({})),
        tool(
            2,
            "orchestrate_spawn",
            json!({
                "label": "pty-worker",
                "driver": "pty",
                "cmd": "echo mcp-pty-ok"
            }),
        ),
        tool(
            3,
            "orchestrate_wait",
            json!({ "labels": ["pty-worker"], "timeout": "5s" }),
        ),
        tool(
            4,
            "orchestrate_read",
            json!({ "label": "pty-worker", "tail": 20 }),
        ),
    ];
    for request in &requests[..3] {
        write_request(&mut child, request);
    }
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut responses = Vec::new();
    while !responses.iter().any(|response: &Value| response["id"] == 3) {
        let mut line = String::new();
        assert!(stdout.read_line(&mut line).unwrap() > 0);
        responses.push(serde_json::from_str(&line).unwrap());
    }
    write_request(&mut child, &requests[3]);
    drop(child.stdin.take());
    for line in stdout.lines() {
        responses.push(serde_json::from_str(&line.unwrap()).unwrap());
    }
    assert!(child.wait().unwrap().success());
    assert_eq!(responses.len(), 4);
    assert_eq!(
        structured(
            responses
                .iter()
                .find(|response| response["id"] == 3)
                .unwrap()
        )["workers"][0]["status"],
        "done"
    );
    assert!(
        structured(
            responses
                .iter()
                .find(|response| response["id"] == 4)
                .unwrap()
        )["text"]
            .as_str()
            .unwrap()
            .contains("mcp-pty-ok"),
        "{}",
        responses
            .iter()
            .find(|response| response["id"] == 4)
            .unwrap()
    );
    let stop = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("fake")
        .arg("--home")
        .arg(home)
        .args(["mux", "server", "stop"])
        .output()
        .unwrap();
    assert!(stop.status.success() || String::from_utf8_lossy(&stop.stderr).contains("not running"));
}

#[cfg(unix)]
#[test]
#[ignore = "benchmark"]
fn bench_mcp_status_against_cli_processes() {
    fn run(home: &std::path::Path, args: &[&str]) {
        let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
            .arg("--engine")
            .arg("fake")
            .arg("--home")
            .arg(home)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    fn rss_kib(pid: u32) -> Option<u64> {
        std::fs::read_to_string(format!("/proc/{pid}/status"))
            .ok()?
            .lines()
            .find_map(|line| {
                line.strip_prefix("VmRSS:")?
                    .split_whitespace()
                    .next()?
                    .parse()
                    .ok()
            })
    }

    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    run(home, &["orchestrate", "init"]);
    run(
        home,
        &[
            "orchestrate",
            "spawn",
            "bench",
            "--prompt",
            "test the orchestrator",
        ],
    );
    run(home, &["orchestrate", "wait", "bench", "--timeout", "20s"]);

    let mut child = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("fake")
        .arg("--home")
        .arg(home)
        .arg("mcp-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    let mut call = |id: u64| {
        line.clear();
        writeln!(
            stdin,
            "{}",
            serde_json::to_string(&tool(id, "orchestrate_status", json!({ "label": "bench" })))
                .unwrap()
        )
        .unwrap();
        stdin.flush().unwrap();
        stdout.read_line(&mut line).unwrap();
        serde_json::from_str::<Value>(&line).unwrap()
    };
    for id in 0..5 {
        call(id);
    }
    let rss_before = rss_kib(child.id());
    let started = std::time::Instant::now();
    for id in 5..205 {
        call(id);
    }
    let mcp_elapsed = started.elapsed();
    let rss_after = rss_kib(child.id());
    let _ = child.kill();
    let _ = child.wait();

    let started = std::time::Instant::now();
    for _ in 0..25 {
        run(home, &["orchestrate", "status", "bench"]);
    }
    let cli_elapsed = started.elapsed();
    let cli_avg = cli_elapsed.as_secs_f64() / 25.0;
    let mcp_avg = mcp_elapsed.as_secs_f64() / 200.0;
    println!("cli_status_avg_ms           {:.3}", cli_avg * 1000.0);
    println!("mcp_status_avg_ms           {:.3}", mcp_avg * 1000.0);
    println!("status_speedup              {:.1}x", cli_avg / mcp_avg);
    println!(
        "mcp_rss_kib_before_after    {:?} -> {:?}",
        rss_before, rss_after
    );
}

#[cfg(unix)]
#[test]
fn mcp_wait_does_not_block_worker_control() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    let mut child = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("fake")
        .arg("--home")
        .arg(home)
        .arg("mcp-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdin = child.stdin.as_mut().unwrap();
    for request in [
        tool(1, "orchestrate_init", json!({})),
        tool(
            2,
            "orchestrate_spawn",
            json!({ "label": "interactive", "driver": "pty", "cmd": "exec /bin/sh" }),
        ),
        tool(
            3,
            "orchestrate_wait",
            json!({ "labels": ["interactive"], "timeout": "10s" }),
        ),
        tool(
            4,
            "orchestrate_send",
            json!({ "label": "interactive", "prompt": "exit" }),
        ),
    ] {
        writeln!(stdin, "{}", serde_json::to_string(&request).unwrap()).unwrap();
    }
    stdin.flush().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut responses = Vec::new();
    while responses
        .iter()
        .filter(|response: &&Value| response["id"].as_u64() == Some(3))
        .count()
        == 0
        || responses
            .iter()
            .filter(|response: &&Value| response["id"].as_u64() == Some(4))
            .count()
            == 0
    {
        let mut line = String::new();
        assert!(stdout.read_line(&mut line).unwrap() > 0, "server exited");
        responses.push(serde_json::from_str(&line).unwrap());
        assert!(
            responses.len() < 10,
            "missing wait/send responses: {responses:?}"
        );
    }
    let wait = responses
        .iter()
        .find(|response| response["id"] == 3)
        .unwrap();
    let send = responses
        .iter()
        .find(|response| response["id"] == 4)
        .unwrap();
    assert_eq!(structured(send)["status"], "running");
    assert_eq!(structured(wait)["workers"][0]["status"], "done");
    drop(child.stdin.take());
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(unix)]
#[test]
fn mcp_cancel_completes_concurrent_wait() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    let mut child = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("fake")
        .arg("--home")
        .arg(home)
        .arg("mcp-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    for request in [
        tool(1, "orchestrate_init", json!({})),
        tool(
            2,
            "orchestrate_spawn",
            json!({ "label": "cancel-me", "driver": "pty", "cmd": "exec /bin/sh" }),
        ),
        tool(
            3,
            "orchestrate_wait",
            json!({ "labels": ["cancel-me"], "timeout": "10s" }),
        ),
        tool(4, "orchestrate_cancel", json!({ "label": "cancel-me" })),
    ] {
        write_request(&mut child, &request);
    }
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut responses = Vec::new();
    while !responses.iter().any(|response: &Value| response["id"] == 3)
        || !responses.iter().any(|response: &Value| response["id"] == 4)
    {
        let mut line = String::new();
        assert!(stdout.read_line(&mut line).unwrap() > 0, "server exited");
        responses.push(serde_json::from_str(&line).unwrap());
        assert!(responses.len() < 10, "missing responses: {responses:?}");
    }
    let wait = responses
        .iter()
        .find(|response| response["id"] == 3)
        .unwrap();
    let cancel = responses
        .iter()
        .find(|response| response["id"] == 4)
        .unwrap();
    assert_eq!(structured(cancel)["status"], "cancelled");
    assert_eq!(structured(wait)["workers"][0]["status"], "cancelled");
    drop(child.stdin.take());
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn skill_setup_writes_agent_instructions_and_mcp_config() {
    let temporary = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("skill")
        .arg("setup")
        .arg("--dir")
        .arg(temporary.path())
        .output()
        .unwrap();
    assert!(output.status.success());
    let skill = std::fs::read_to_string(temporary.path().join("SKILL.md")).unwrap();
    let config = std::fs::read_to_string(temporary.path().join("mcp.json")).unwrap();
    assert!(skill.contains("orchestrate_spawn"));
    assert!(config.contains("mcp-server"));
}

#[test]
fn mcp_wait_rejects_unknown_worker_labels() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    let mut child = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("fake")
        .arg("--home")
        .arg(home)
        .arg("mcp-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    write_request(&mut child, &tool(1, "orchestrate_init", json!({})));
    write_request(
        &mut child,
        &tool(
            2,
            "orchestrate_wait",
            json!({ "labels": ["missing-worker"], "timeout": "60s" }),
        ),
    );
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let first = read_response(&mut stdout).unwrap();
    let second = read_response(&mut stdout).unwrap();
    assert_eq!(first["id"], 1);
    assert_eq!(second["id"], 2);
    assert_eq!(second["result"]["isError"], true);
    assert!(
        second["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("no worker matches"),
        "{second}"
    );
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
}

#[cfg(unix)]
#[test]
fn mcp_wait_notifications_are_ignored_and_eof_exits() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    let mut child = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("fake")
        .arg("--home")
        .arg(home)
        .arg("mcp-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    write_request(&mut child, &tool(1, "orchestrate_init", json!({})));
    write_request(
        &mut child,
        &tool(
            2,
            "orchestrate_spawn",
            json!({ "label": "interactive", "driver": "pty", "cmd": "exec /bin/sh" }),
        ),
    );
    write_request(
        &mut child,
        &json!({
            "jsonrpc": "2.0",
            "method": "tools/call",
            "params": {
                "name": "orchestrate_wait",
                "arguments": { "labels": ["interactive"], "timeout": "60s" }
            }
        }),
    );
    drop(child.stdin.take());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "mcp server hung after stdin EOF"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(child.wait().unwrap().success());
    let stop = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("fake")
        .arg("--home")
        .arg(home)
        .args(["mux", "server", "stop"])
        .output()
        .unwrap();
    assert!(stop.status.success() || String::from_utf8_lossy(&stop.stderr).contains("not running"));
}

fn init_git_repo(path: &std::path::Path) {
    std::fs::create_dir_all(path).unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.email", "test@example.com"],
        vec!["config", "user.name", "Test"],
    ] {
        let output = Command::new("git")
            .current_dir(path)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    std::fs::write(path.join("tracked.txt"), "base\n").unwrap();
    for args in [
        vec!["add", "tracked.txt"],
        vec!["commit", "-q", "-m", "base"],
    ] {
        let output = Command::new("git")
            .current_dir(path)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[cfg(unix)]
#[test]
fn mcp_duplicate_worktree_spawn_does_not_create_git_side_effects() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path().join("home");
    let repo = temporary.path().join("repo");
    std::fs::create_dir(&home).unwrap();
    init_git_repo(&repo);
    let mut child = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("fake")
        .arg("--home")
        .arg(&home)
        .arg("mcp-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    write_request(&mut child, &tool(1, "orchestrate_init", json!({})));
    write_request(
        &mut child,
        &tool(
            2,
            "orchestrate_spawn",
            json!({
                "label": "duplicate-mcp-worker",
                "driver": "pty",
                "cmd": "echo first",
                "cwd": repo,
            }),
        ),
    );
    write_request(
        &mut child,
        &tool(
            3,
            "orchestrate_spawn",
            json!({
                "label": "duplicate-mcp-worker",
                "driver": "pty",
                "cmd": "echo duplicate",
                "worktree": true,
                "branch": "mcp-leaked-branch",
                "cwd": repo,
            }),
        ),
    );
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let first = read_response(&mut stdout).unwrap();
    let second = read_response(&mut stdout).unwrap();
    let third = read_response(&mut stdout).unwrap();
    assert_eq!(first["id"], 1);
    assert_eq!(second["id"], 2);
    assert_eq!(third["id"], 3);
    assert_eq!(third["result"]["isError"], true);
    assert!(
        third["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("already exists"),
        "{third}"
    );
    assert!(!repo.join(".worktrees/mcp-leaked-branch").exists());
    let branches = Command::new("git")
        .current_dir(&repo)
        .args(["branch", "--list", "mcp-leaked-branch"])
        .output()
        .unwrap();
    assert!(
        branches.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&branches.stdout)
    );
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    let _ = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("fake")
        .arg("--home")
        .arg(&home)
        .args(["mux", "server", "stop"])
        .output();
}

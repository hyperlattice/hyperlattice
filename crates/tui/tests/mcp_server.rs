use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio};

fn serve(home: &Path, requests: &[Value]) -> Output {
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
    let mut stdin = child.stdin.take().unwrap();
    for request in requests {
        writeln!(stdin, "{}", serde_json::to_string(request).unwrap()).unwrap();
    }
    drop(stdin);
    child.wait_with_output().unwrap()
}

fn request(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}

fn tool_request(id: u64, name: &str, arguments: Value) -> Value {
    request(id, "tools/call", json!({"name":name,"arguments":arguments}))
}

fn responses(output: &Output) -> Vec<Value> {
    assert!(
        output.status.success(),
        "server failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn result(rows: &[Value], id: u64) -> &Value {
    rows.iter()
        .find(|row| row["id"] == id)
        .and_then(|row| row.get("result"))
        .unwrap_or_else(|| panic!("missing result id {id} in {rows:?}"))
}

fn structured(rows: &[Value], id: u64) -> Value {
    let result = result(rows, id);
    assert!(
        !result["isError"].as_bool().unwrap(),
        "{}",
        result["content"][0]["text"]
    );
    result["structuredContent"].clone()
}

#[test]
fn stdio_server_negotiates_and_reports_jsonrpc_errors() {
    let temporary = tempfile::tempdir().unwrap();
    let output = serve(
        temporary.path(),
        &[
            request(
                1,
                "initialize",
                json!({"protocolVersion":"2099-01-01","capabilities":{},"clientInfo":{"name":"test","version":"0"}}),
            ),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":101}),
            json!({"jsonrpc":"2.0","id":102,"method":123}),
            request(2, "ping", json!({})),
            request(3, "tools/list", json!({})),
            request(4, "missing/method", json!({})),
            tool_request(5, "missing_tool", json!({})),
        ],
    );
    let rows = responses(&output);
    assert_eq!(rows.len(), 7);
    assert_eq!(result(&rows, 1)["protocolVersion"], "2025-06-18");
    assert_eq!(result(&rows, 1)["serverInfo"]["name"], "hyperlattice");
    for id in [101, 102] {
        let error = rows
            .iter()
            .find(|row| row["id"] == id)
            .and_then(|row| row.get("error"))
            .unwrap_or_else(|| panic!("missing invalid-request error {id}"));
        assert_eq!(error["code"], -32600);
    }
    assert_eq!(result(&rows, 2), &json!({}));
    let tools = result(&rows, 3)["tools"].as_array().unwrap();
    for name in [
        "hyperlattice_session_list",
        "hyperlattice_session_read",
        "hyperlattice_run_create",
        "hyperlattice_worker_start",
        "hyperlattice_worker_send",
        "hyperlattice_worker_list",
        "hyperlattice_worker_status",
        "hyperlattice_worker_read",
        "hyperlattice_worker_wait",
        "hyperlattice_worker_cancel",
        "hyperlattice_run_events",
    ] {
        assert!(tools.iter().any(|tool| tool["name"] == name), "{name}");
    }
    let error = rows
        .iter()
        .find(|row| row["id"] == 4)
        .and_then(|row| row.get("error"))
        .unwrap();
    assert_eq!(error["code"], -32601);
    assert!(result(&rows, 5)["isError"].as_bool().unwrap());
}

struct ServerConversation {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

fn start_server(home: &Path) -> ServerConversation {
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
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    ServerConversation {
        child,
        stdin,
        stdout,
    }
}

impl ServerConversation {
    fn call(&mut self, request: Value) -> Value {
        writeln!(self.stdin, "{}", serde_json::to_string(&request).unwrap()).unwrap();
        self.stdin.flush().unwrap();
        let mut line = String::new();
        let read = self.stdout.read_line(&mut line).unwrap();
        assert!(read > 0, "server closed stdout while awaiting {request}");
        serde_json::from_str(&line).unwrap()
    }

    fn read_response(&mut self) -> Value {
        let mut line = String::new();
        let read = self.stdout.read_line(&mut line).unwrap();
        assert!(read > 0, "server closed stdout");
        serde_json::from_str(&line).unwrap()
    }

    fn finish(self) -> Output {
        drop(self.stdin);
        self.child.wait_with_output().unwrap()
    }
}

fn one_result(response: &Value) -> &Value {
    response
        .get("result")
        .unwrap_or_else(|| panic!("missing result in {response}"))
}

fn one_structured(response: &Value) -> Value {
    let result = one_result(response);
    assert!(
        !result["isError"].as_bool().unwrap(),
        "{}",
        result["content"][0]["text"]
    );
    result["structuredContent"].clone()
}

#[test]
fn stdio_server_controls_a_fake_worker_lifecycle() {
    let temporary = tempfile::tempdir().unwrap();
    let mut server = start_server(temporary.path());
    let initialize = server.call(request(
        1,
        "initialize",
        json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"0"}}),
    ));
    assert_eq!(one_result(&initialize)["protocolVersion"], "2025-06-18");

    let run_response = server.call(tool_request(
        2,
        "hyperlattice_run_create",
        json!({"name":"mcp-test","goal":"verify the worker lifecycle"}),
    ));
    let run = one_structured(&run_response);
    assert_eq!(run["name"], "mcp-test");

    let started = server.call(tool_request(
        3,
        "hyperlattice_worker_start",
        json!({"label":"worker-a","prompt":"- test the orchestrator"}),
    ));
    assert_eq!(one_structured(&started)["label"], "worker-a");
    let waited = server.call(tool_request(
        4,
        "hyperlattice_worker_wait",
        json!({"labels":["worker-a"],"timeout":"20s"}),
    ));
    let waited = one_structured(&waited);
    assert_eq!(waited["workers"][0]["label"], "worker-a");
    assert_eq!(waited["workers"][0]["status"], "done");

    let status = server.call(tool_request(
        5,
        "hyperlattice_worker_status",
        json!({"label":"worker-a"}),
    ));
    assert_eq!(one_structured(&status)["status"], "done");

    let started_b = server.call(tool_request(
        12,
        "hyperlattice_worker_start",
        json!({"label":"worker-b"}),
    ));
    assert_eq!(one_structured(&started_b)["label"], "worker-b");
    let sent = server.call(tool_request(
        9,
        "hyperlattice_worker_send",
        json!({"label":"worker-b","prompt":"--help"}),
    ));
    assert_eq!(one_structured(&sent)["sent"], true);
    let waited_b = server.call(tool_request(
        10,
        "hyperlattice_worker_wait",
        json!({"labels":["worker-b"],"timeout":"20s"}),
    ));
    assert_eq!(one_structured(&waited_b)["workers"][0]["status"], "done");

    let read = server.call(tool_request(
        6,
        "hyperlattice_worker_read",
        json!({"label":"worker-a","tail":120}),
    ));
    let read = one_structured(&read);
    assert!(read["count"].as_u64().unwrap() > 0);
    assert!(
        serde_json::to_string(&read)
            .unwrap()
            .contains("token refresh"),
        "{read}"
    );

    let events = server.call(tool_request(
        7,
        "hyperlattice_run_events",
        json!({"tail":20}),
    ));
    let events = one_structured(&events);
    assert!(
        serde_json::to_string(&events)
            .unwrap()
            .contains("worker_completed"),
        "{events}"
    );

    let sessions = server.call(tool_request(
        8,
        "hyperlattice_session_list",
        json!({"limit":20}),
    ));
    assert!(one_structured(&sessions)["count"].as_u64().unwrap() > 0);
    let export = server.call(tool_request(
        11,
        "hyperlattice_session_read",
        json!({"session":"Workspace","maxChars":1000}),
    ));
    let export = one_result(&export);
    assert!(
        !export["isError"].as_bool().unwrap(),
        "{}",
        export["content"][0]["text"]
    );
    assert!(
        export["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("# Workspace")
    );

    let output = server.finish();
    assert!(
        output.status.success(),
        "server failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn empty_string_request_ids_are_preserved() {
    let temporary = tempfile::tempdir().unwrap();
    let output = serve(
        temporary.path(),
        &[json!({"jsonrpc":"2.0","id":"","method":"ping","params":{}})],
    );
    let rows = responses(&output);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], "");
    assert_eq!(rows[0]["result"], json!({}));
}

#[test]
fn non_object_tool_arguments_are_rejected_without_mutating_state() {
    let temporary = tempfile::tempdir().unwrap();
    let output = serve(
        temporary.path(),
        &[tool_request(
            1,
            "hyperlattice_run_create",
            json!(["not", "an", "object"]),
        )],
    );
    let rows = responses(&output);
    let error = rows[0].get("error").unwrap_or_else(|| panic!("{rows:?}"));
    assert_eq!(error["code"], -32602);
    assert!(!temporary.path().join("data/orchestrator").exists());
}

#[test]
fn pipelined_waits_stay_bound_to_their_original_run() {
    let temporary = tempfile::tempdir().unwrap();
    let mut server = start_server(temporary.path());
    let run_a = server.call(tool_request(
        1,
        "hyperlattice_run_create",
        json!({"name":"run-a"}),
    ));
    let run_a_id = one_structured(&run_a)["id"].as_str().unwrap().to_owned();
    let started = server.call(tool_request(
        2,
        "hyperlattice_worker_start",
        json!({"label":"worker-a","prompt":"- test the orchestrator"}),
    ));
    assert!(!one_result(&started)["isError"].as_bool().unwrap());

    writeln!(
        server.stdin,
        "{}",
        serde_json::to_string(&request(
            10,
            "tools/call",
            json!({"name":"hyperlattice_worker_wait"}),
        ))
        .unwrap()
    )
    .unwrap();
    writeln!(
        server.stdin,
        "{}",
        serde_json::to_string(&tool_request(
            11,
            "hyperlattice_run_create",
            json!({"name":run_a_id})
        ))
        .unwrap()
    )
    .unwrap();
    server.stdin.flush().unwrap();

    let mut wait_response = None;
    let mut create_response = None;
    for _ in 0..2 {
        let response = server.read_response();
        if response["id"] == 10 {
            wait_response = Some(response);
        } else if response["id"] == 11 {
            create_response = Some(response);
        }
    }
    assert!(create_response.is_some(), "missing run creation response");
    let wait_response = wait_response.expect("missing wait response");
    let result = one_result(&wait_response);
    assert!(
        !result["isError"].as_bool().unwrap(),
        "{}",
        result["content"][0]["text"]
    );
    assert_eq!(
        result["structuredContent"]["workers"][0]["label"],
        "worker-a"
    );

    let output = server.finish();
    assert!(
        output.status.success(),
        "server failed
stdout:
{}
stderr:
{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn worker_waits_are_cancellable_and_do_not_block_control() {
    let temporary = tempfile::tempdir().unwrap();
    let output = serve(
        temporary.path(),
        &[
            tool_request(10, "hyperlattice_run_create", json!({"name":"cancel-test"})),
            tool_request(
                11,
                "hyperlattice_worker_start",
                json!({"label":"idle-worker"}),
            ),
            tool_request(
                1,
                "hyperlattice_worker_wait",
                json!({"labels":["idle-worker"],"timeout":"10m"}),
            ),
            json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}),
            request(2, "ping", json!({})),
            tool_request(
                3,
                "hyperlattice_worker_cancel",
                json!({"label":"idle-worker"}),
            ),
        ],
    );
    let rows = responses(&output);
    assert_eq!(rows.len(), 5, "{rows:?}");
    let error = rows
        .iter()
        .find(|row| row["id"] == 1)
        .and_then(|row| row.get("error"))
        .unwrap_or_else(|| panic!("missing cancellation error in {rows:?}"));
    assert_eq!(error["code"], -32800);
    assert_eq!(result(&rows, 2), &json!({}));
    assert_eq!(structured(&rows, 3)["status"], "cancelled");
}

#[test]
fn malformed_tool_requests_do_not_mutate_orchestration_state() {
    let temporary = tempfile::tempdir().unwrap();
    let output = serve(
        temporary.path(),
        &[
            json!({"jsonrpc":"2.0","method":"tools/call","params":{"name":"hyperlattice_run_create","arguments":{"name":"bad"}}}),
            json!({"jsonrpc":"1.0","id":20,"method":"tools/call","params":{"name":"hyperlattice_run_create","arguments":{"name":"bad"}}}),
            json!({"jsonrpc":"2.0","id":true,"method":"tools/call","params":{"name":"hyperlattice_run_create","arguments":{"name":"bad"}}}),
        ],
    );
    let rows = responses(&output);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows.iter().all(|row| row.get("error").is_some()));
    assert!(
        !temporary.path().join("data/orchestrator").exists(),
        "malformed requests created orchestration state"
    );
}

#[test]
fn wrongly_typed_run_selectors_are_rejected() {
    let temporary = tempfile::tempdir().unwrap();
    let output = serve(
        temporary.path(),
        &[
            tool_request(1, "hyperlattice_run_create", json!({})),
            tool_request(2, "hyperlattice_worker_start", json!({"label":"typed-run"})),
            tool_request(
                3,
                "hyperlattice_worker_cancel",
                json!({"label":"typed-run","run":1}),
            ),
            tool_request(
                5,
                "hyperlattice_worker_wait",
                json!({"labels":["typed-run"],"run":1,"timeout":"1s"}),
            ),
            tool_request(
                4,
                "hyperlattice_worker_cancel",
                json!({"label":"typed-run"}),
            ),
        ],
    );
    let rows = responses(&output);
    let invalid = result(&rows, 3);
    assert!(invalid["isError"].as_bool().unwrap());
    assert!(
        invalid["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("argument run must be a string"),
        "{invalid}"
    );
    let invalid_wait = result(&rows, 5);
    assert!(invalid_wait["isError"].as_bool().unwrap());
    assert!(
        invalid_wait["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("argument run must be a string"),
        "{invalid_wait}"
    );
    assert_eq!(structured(&rows, 4)["status"], "cancelled");
}

fn init_git_repo(path: &Path) {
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
        assert!(output.status.success());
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
        assert!(output.status.success());
    }
}

#[test]
fn worker_diffs_honor_max_chars() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path().join("home");
    let repo = temporary.path().join("repo");
    std::fs::create_dir(&home).unwrap();
    init_git_repo(&repo);
    let mut large = String::from("base\n");
    for index in 0..180 {
        large.push_str(&format!("changed line {index:04}\n"));
    }
    std::fs::write(repo.join("tracked.txt"), large).unwrap();

    let output = serve(
        &home,
        &[
            tool_request(1, "hyperlattice_run_create", json!({})),
            tool_request(
                2,
                "hyperlattice_worker_start",
                json!({"label":"diff-worker","cwd":repo.to_str().unwrap()}),
            ),
            tool_request(
                3,
                "hyperlattice_worker_read",
                json!({"label":"diff-worker","diff":true,"maxChars":1000}),
            ),
        ],
    );
    let rows = responses(&output);
    let diff = structured(&rows, 3);
    assert_eq!(diff["diff"].as_str().unwrap().chars().count(), 1000);
    assert_eq!(diff["diffTruncated"], true);
    assert!(diff["diffTotalChars"].as_u64().unwrap() > 1000);
    let text = result(&rows, 3)["content"][0]["text"].as_str().unwrap();
    assert!(!text.contains("changed line 0179"), "{text}");
}

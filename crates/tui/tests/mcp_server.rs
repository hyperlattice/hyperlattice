use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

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

#[test]
fn stdio_server_controls_a_fake_worker_lifecycle() {
    let temporary = tempfile::tempdir().unwrap();
    let output = serve(
        temporary.path(),
        &[
            request(
                1,
                "initialize",
                json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"0"}}),
            ),
            tool_request(
                2,
                "hyperlattice_run_create",
                json!({"name":"mcp-test","goal":"verify the worker lifecycle"}),
            ),
            tool_request(
                3,
                "hyperlattice_worker_start",
                json!({"label":"worker-a","prompt":"- test the orchestrator"}),
            ),
            tool_request(
                4,
                "hyperlattice_worker_wait",
                json!({"labels":["worker-a"],"timeout":"20s"}),
            ),
            tool_request(5, "hyperlattice_worker_status", json!({"label":"worker-a"})),
            tool_request(12, "hyperlattice_worker_start", json!({"label":"worker-b"})),
            tool_request(
                9,
                "hyperlattice_worker_send",
                json!({"label":"worker-b","prompt":"--help"}),
            ),
            tool_request(
                10,
                "hyperlattice_worker_wait",
                json!({"labels":["worker-b"],"timeout":"20s"}),
            ),
            tool_request(
                6,
                "hyperlattice_worker_read",
                json!({"label":"worker-a","tail":120}),
            ),
            tool_request(7, "hyperlattice_run_events", json!({"tail":20})),
            tool_request(8, "hyperlattice_session_list", json!({"limit":20})),
            tool_request(
                11,
                "hyperlattice_session_read",
                json!({"session":"Workspace","maxChars":1000}),
            ),
        ],
    );
    let rows = responses(&output);
    let run = structured(&rows, 2);
    assert_eq!(run["name"], "mcp-test");
    assert_eq!(structured(&rows, 3)["label"], "worker-a");
    let waited = structured(&rows, 4);
    assert_eq!(waited["workers"][0]["label"], "worker-a");
    assert_eq!(waited["workers"][0]["status"], "done");
    assert_eq!(structured(&rows, 5)["status"], "done");
    assert_eq!(structured(&rows, 9)["sent"], true);
    assert_eq!(structured(&rows, 10)["workers"][0]["status"], "done");
    let read = structured(&rows, 6);
    assert!(read["count"].as_u64().unwrap() > 0);
    assert!(
        serde_json::to_string(&read)
            .unwrap()
            .contains("token refresh"),
        "{read}"
    );
    let events = structured(&rows, 7);
    assert!(
        serde_json::to_string(&events)
            .unwrap()
            .contains("worker_completed"),
        "{events}"
    );
    assert!(structured(&rows, 8)["count"].as_u64().unwrap() > 0);
    let export = result(&rows, 11);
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
}

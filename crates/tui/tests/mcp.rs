use std::path::Path;
use std::process::{Command, Output};

fn mcp(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("fake")
        .arg("--config-dir")
        .arg(dir.join("config"))
        .arg("--data-dir")
        .arg(dir.join("data"))
        .arg("mcp")
        .args(args)
        .output()
        .unwrap()
}

fn rows(output: &Output) -> Vec<serde_json::Value> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn mcp_json_reports_servers_tools_and_states() {
    let dir = tempfile::tempdir().unwrap();
    let output = mcp(dir.path(), &["--json", "--account", "claude"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows = rows(&output);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["account"], "claude-main");
    let servers = rows[0]["servers"].as_array().unwrap();
    assert!(servers.iter().any(|server| {
        server["name"] == "github"
            && server["transport"] == "stdio"
            && server["state"] == "connected"
            && server["tools"][0] == "list_pull_requests"
    }));
    assert!(
        servers
            .iter()
            .any(|server| { server["name"] == "postgres" && server["state"] == "needs-auth" })
    );
}

#[test]
fn mcp_human_output_is_tab_separated() {
    let dir = tempfile::tempdir().unwrap();
    let output = mcp(dir.path(), &["--account", "claude"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("claude-main	claude	github	stdio	connected	list_pull_requests"));
    assert!(stdout.contains("claude-main	claude	postgres	http	needs-auth	query"));
}

#[test]
fn mcp_rejects_an_unknown_account() {
    let dir = tempfile::tempdir().unwrap();
    let output = mcp(dir.path(), &["--account", "missing"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("no account matches missing"), "{stderr}");
}

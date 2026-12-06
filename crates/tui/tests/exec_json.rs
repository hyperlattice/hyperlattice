use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output};

fn exec(dir: &Path, args: &[&str]) -> Output {
    let workspace = dir.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .current_dir(&workspace)
        .arg("--engine")
        .arg("fake")
        .arg("--config-dir")
        .arg(dir.join("config"))
        .arg("--data-dir")
        .arg(dir.join("data"))
        .arg("exec")
        .args(args)
        .output()
        .unwrap()
}

fn lines(output: &Output) -> Vec<Value> {
    let stdout = String::from_utf8(output.stdout.clone()).unwrap();
    assert!(stdout.ends_with('\n'), "{stdout}");
    stdout
        .lines()
        .map(|line| {
            let value: Value = serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("not JSON: {line:?}: {error}"));
            assert!(value.is_object(), "{line}");
            assert!(value["type"].is_string(), "{line}");
            value
        })
        .collect()
}

fn text_deltas(lines: &[Value]) -> String {
    lines
        .iter()
        .filter_map(|line| line["event"]["TextDelta"].as_str())
        .collect()
}

#[test]
fn json_mode_streams_events_then_a_result_and_saves_the_last_message() {
    let dir = tempfile::tempdir().unwrap();
    let saved = dir.path().join("answer.md");
    let output = exec(
        dir.path(),
        &[
            "--json",
            "--output-last-message",
            saved.to_str().unwrap(),
            "explain the token refresh",
        ],
    );
    assert_eq!(output.status.code(), Some(0));
    let lines = lines(&output);
    assert_eq!(lines[0]["type"], "turn_started");
    let session = lines[0]["session"].as_str().unwrap().to_owned();
    let result = lines.last().unwrap();
    assert_eq!(result["type"], "result");
    assert_eq!(result["success"], true);
    assert!(result["error"].is_null());
    assert_eq!(result["session"], session.as_str());
    let agent = &lines[1..lines.len() - 1];
    assert!(agent.iter().all(|line| line["type"] == "agent"));
    assert!(agent.iter().all(|line| line["session"] == session.as_str()));
    assert_eq!(agent.last().unwrap()["event"]["TurnEnded"], "EndTurn");
    let first_text = agent
        .iter()
        .position(|line| line["event"]["TextDelta"].is_string())
        .unwrap();
    let first_tool = agent
        .iter()
        .position(|line| line["event"]["ToolCall"].is_object())
        .unwrap();
    assert!(first_text < first_tool);
    let response = text_deltas(agent);
    assert!(!response.is_empty());
    assert_eq!(result["response"], response.as_str());
    let usage = &result["usage"];
    assert!(usage["input_tokens"].as_u64().unwrap() > 0, "{result}");
    assert!(usage["output_tokens"].as_u64().unwrap() > 0, "{result}");
    assert!(usage["cost_usd"].as_f64().unwrap() > 0.0, "{result}");
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), response);
}

#[test]
fn session_option_continues_the_existing_session() {
    let dir = tempfile::tempdir().unwrap();
    let perf_pass = "00000000-0000-0000-0000-000000000c03";
    for account in ["codex-personal", "codex"] {
        let output = exec(
            dir.path(),
            &[
                "--json",
                "--session",
                perf_pass,
                "--account",
                account,
                "explain the token refresh",
            ],
        );
        assert_eq!(output.status.code(), Some(0));
        let lines = lines(&output);
        assert_eq!(lines[0]["type"], "turn_started");
        assert_eq!(lines[0]["session"], perf_pass);
        assert_eq!(lines.last().unwrap()["type"], "result");
        assert_eq!(lines.last().unwrap()["success"], true);
        assert_eq!(lines.last().unwrap()["session"], perf_pass);
    }
}

#[test]
fn last_option_continues_the_latest_matching_session() {
    let dir = tempfile::tempdir().unwrap();
    let latest = "00000000-0000-0000-0000-000000000c06";
    let output = exec(dir.path(), &["--json", "--last", "continue the work"]);
    assert_eq!(output.status.code(), Some(0));
    let latest_lines = lines(&output);
    assert_eq!(latest_lines[0]["session"], latest);
    assert_eq!(latest_lines.last().unwrap()["session"], latest);

    let personal = "00000000-0000-0000-0000-000000000c03";
    let output = exec(
        dir.path(),
        &[
            "--json",
            "--last",
            "--account",
            "codex-personal",
            "continue the work",
        ],
    );
    assert_eq!(output.status.code(), Some(0));
    let personal_lines = lines(&output);
    assert_eq!(personal_lines[0]["session"], personal);
    assert_eq!(personal_lines.last().unwrap()["session"], personal);
}

#[test]
fn context_option_reuses_prior_session_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let failed_preview = "00000000-0000-0000-0000-000000000c05";
    let output = exec(
        dir.path(),
        &[
            "--json",
            "--context",
            failed_preview,
            "summarize the prior result",
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    let lines = lines(&output);
    assert_eq!(lines[0]["type"], "turn_started");
    assert_eq!(lines.last().unwrap()["type"], "result");
    assert_eq!(lines.last().unwrap()["success"], false);
}

#[test]
fn repeated_context_options_combine_prior_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let plan = "00000000-0000-0000-0000-000000000c04";
    let failed_preview = "00000000-0000-0000-0000-000000000c05";
    let output = exec(
        dir.path(),
        &[
            "--json",
            "--context",
            plan,
            "--context",
            failed_preview,
            "combine the prior plans",
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    let lines = lines(&output);
    assert_eq!(lines[0]["type"], "turn_started");
    assert_eq!(lines.last().unwrap()["success"], false);

    let output = exec(
        dir.path(),
        &[
            "--context",
            plan,
            "--context",
            plan,
            "--context",
            plan,
            "--context",
            plan,
            "--context",
            plan,
            "too much context",
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("at most four --context sessions")
    );
}

#[test]
fn context_query_filters_prior_session_entries() {
    let dir = tempfile::tempdir().unwrap();
    let failed_preview = "00000000-0000-0000-0000-000000000c05";
    let output = exec(
        dir.path(),
        &[
            "--json",
            "--context",
            failed_preview,
            "--context-query",
            "preview deploy",
            "use only matching prior context",
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(lines(&output)[0]["type"], "turn_started");

    let output = exec(
        dir.path(),
        &[
            "--context",
            failed_preview,
            "--context-query",
            "not-present-in-the-transcript",
            "use only matching prior context",
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("no transcript text matching --context-query")
    );
    assert!(output.stdout.is_empty());
}

#[test]
fn context_option_rejects_unknown_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let output = exec(
        dir.path(),
        &[
            "--json",
            "--context",
            "00000000-0000-0000-0000-000000000fff",
            "summarize the prior result",
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    let lines = lines(&output);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["type"], "result");
    assert_eq!(lines[0]["success"], false);
    assert!(
        lines[0]["error"]
            .as_str()
            .unwrap()
            .contains("no context session matches"),
        "{}",
        lines[0]
    );
}

#[test]
fn session_option_rejects_unknown_conflicting_and_cwd_uses() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    let perf_pass = "00000000-0000-0000-0000-000000000c03";
    for args in [
        &[
            "--json",
            "--session",
            "00000000-0000-0000-0000-00000000dead",
            "hello",
        ][..],
        &[
            "--json",
            "--session",
            perf_pass,
            "--account",
            "codex-work",
            "hello",
        ][..],
        &[
            "--json",
            "--session",
            perf_pass,
            "--cwd",
            workspace.to_str().unwrap(),
            "hello",
        ][..],
        &[
            "--json",
            "--last",
            "--cwd",
            workspace.to_str().unwrap(),
            "hello",
        ][..],
    ] {
        let output = exec(dir.path(), args);
        assert_eq!(output.status.code(), Some(1));
        let lines = lines(&output);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["type"], "result");
        assert_eq!(lines[0]["success"], false);
        assert!(!lines[0]["error"].as_str().unwrap().is_empty());
    }
}

#[test]
fn fork_option_copies_the_session_before_running() {
    let dir = tempfile::tempdir().unwrap();
    let perf_pass = "00000000-0000-0000-0000-000000000c03";
    let output = exec(
        dir.path(),
        &[
            "--json",
            "--fork",
            perf_pass,
            "--account",
            "codex-personal",
            "explain the token refresh",
        ],
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let lines = lines(&output);
    assert_eq!(lines[0]["type"], "turn_started");
    assert_eq!(lines[0]["parent"], perf_pass);
    assert_ne!(lines[0]["session"], perf_pass);
    assert_eq!(lines.last().unwrap()["type"], "result");
    assert_eq!(lines.last().unwrap()["success"], true);
    assert_eq!(lines.last().unwrap()["session"], lines[0]["session"]);
}

#[test]
fn fork_option_rejects_unknown_conflicting_and_cwd_uses() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    let perf_pass = "00000000-0000-0000-0000-000000000c03";
    for args in [
        &[
            "--json",
            "--fork",
            "00000000-0000-0000-0000-00000000dead",
            "hello",
        ][..],
        &[
            "--json",
            "--fork",
            perf_pass,
            "--account",
            "codex-work",
            "hello",
        ][..],
        &[
            "--json",
            "--fork",
            perf_pass,
            "--cwd",
            workspace.to_str().unwrap(),
            "hello",
        ][..],
        &["--json", "--fork", perf_pass, "--last", "hello"][..],
        &["--json", "--fork", perf_pass, "--worktree", "hello"][..],
    ] {
        let output = exec(dir.path(), args);
        assert_eq!(output.status.code(), Some(1));
        let lines = lines(&output);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["type"], "result");
        assert_eq!(lines[0]["success"], false);
        assert!(!lines[0]["error"].as_str().unwrap().is_empty());
    }
}

#[test]
fn worktree_option_creates_a_branch_scoped_session() {
    let dir = tempfile::tempdir().unwrap();
    let output = exec(
        dir.path(),
        &[
            "--json",
            "--worktree",
            "--branch",
            "agent/token-refresh",
            "explain the token refresh",
        ],
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let lines = lines(&output);
    assert_eq!(lines[0]["type"], "turn_started");
    assert_eq!(lines[0]["worktree"], true);
    assert_eq!(lines[0]["branch"], "agent/token-refresh");
    assert!(
        lines[0]["cwd"]
            .as_str()
            .unwrap()
            .contains(".worktrees/agent-token-refresh"),
        "{:?}",
        lines[0]
    );
    assert_eq!(lines.last().unwrap()["type"], "result");
    assert_eq!(lines.last().unwrap()["success"], true);
}

#[test]
fn worktree_options_reject_conflicting_uses() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        &["--json", "--worktree", "--last", "hello"][..],
        &["--json", "--branch", "agent/test", "hello"][..],
    ] {
        let output = exec(dir.path(), args);
        assert_eq!(output.status.code(), Some(1));
        let lines = lines(&output);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["type"], "result");
        assert_eq!(lines[0]["success"], false);
        assert!(!lines[0]["error"].as_str().unwrap().is_empty());
    }
}

#[test]
fn exec_accepts_image_and_file_attachments() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("pixel.png");
    let file = dir.path().join("notes.txt");
    std::fs::write(&image, b"\x89PNG\r\n\x1a\n").unwrap();
    std::fs::write(&file, "token refresh notes").unwrap();
    let output = exec(
        dir.path(),
        &[
            "--json",
            "--image",
            image.to_str().unwrap(),
            "--file",
            file.to_str().unwrap(),
            "describe these inputs",
        ],
    );
    assert_eq!(output.status.code(), Some(0));
    let lines = lines(&output);
    assert_eq!(lines.last().unwrap()["type"], "result");
    assert_eq!(lines.last().unwrap()["success"], true);
}

#[test]
fn exec_rejects_missing_or_unsupported_attachments() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.txt");
    let unsupported = dir.path().join("notes.txt");
    std::fs::write(&unsupported, "plain text").unwrap();
    for args in [
        &["--json", "--file", missing.to_str().unwrap(), "hello"][..],
        &["--json", "--image", unsupported.to_str().unwrap(), "hello"][..],
    ] {
        let output = exec(dir.path(), args);
        assert_eq!(output.status.code(), Some(1));
        let lines = lines(&output);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["type"], "result");
        assert_eq!(lines[0]["success"], false);
    }
}

#[test]
fn human_mode_prints_only_the_reply_text() {
    let dir = tempfile::tempdir().unwrap();
    let saved = dir.path().join("answer.md");
    let output = exec(
        dir.path(),
        &[
            "--output-last-message",
            saved.to_str().unwrap(),
            "explain the token refresh",
        ],
    );
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let response = std::fs::read_to_string(&saved).unwrap();
    assert!(response.starts_with("I'll start by reading"), "{response}");
    assert_eq!(stdout, format!("{response}\n"));
    assert!(stdout.lines().all(|line| !line.starts_with('{')));
}

#[test]
fn a_failed_turn_ends_with_a_failed_result_and_a_nonzero_exit() {
    let dir = tempfile::tempdir().unwrap();
    let saved = dir.path().join("answer.md");
    let output = exec(
        dir.path(),
        &[
            "--json",
            "--output-last-message",
            saved.to_str().unwrap(),
            "make the deploy fail",
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    let lines = lines(&output);
    assert_eq!(lines[0]["type"], "turn_started");
    let error = lines
        .iter()
        .position(|line| line["event"]["Error"]["message"].is_string())
        .unwrap();
    let result = lines.last().unwrap();
    assert!(error < lines.len() - 1);
    assert_eq!(result["type"], "result");
    assert_eq!(result["success"], false);
    assert_eq!(result["session"], lines[0]["session"]);
    assert_eq!(result["error"], lines[error]["event"]["Error"]["message"]);
    assert_eq!(result["response"], text_deltas(&lines).as_str());
    assert!(!saved.exists());
}

#[test]
fn a_startup_failure_is_a_json_result() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        &["--json", "--account", "nobody", "hello"][..],
        &["--json", "   "][..],
    ] {
        let output = exec(dir.path(), args);
        assert_eq!(output.status.code(), Some(1));
        let lines = lines(&output);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["type"], "result");
        assert_eq!(lines[0]["success"], false);
        assert!(lines[0]["session"].is_null());
        assert_eq!(lines[0]["response"], "");
        assert!(!lines[0]["error"].as_str().unwrap().is_empty());
    }
}

#[test]
fn a_timed_out_run_ends_with_a_failed_result() {
    let dir = tempfile::tempdir().unwrap();
    let output = exec(
        dir.path(),
        &["--json", "--timeout", "1", "explain the token refresh"],
    );
    assert_eq!(output.status.code(), Some(1));
    let lines = lines(&output);
    assert_eq!(lines[0]["type"], "turn_started");
    let result = lines.last().unwrap();
    assert_eq!(result["type"], "result");
    assert_eq!(result["success"], false);
    assert_eq!(result["session"], lines[0]["session"]);
    assert_eq!(result["error"], "headless run timed out");
}

#[test]
fn a_stdin_timeout_is_a_json_result() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .current_dir(&workspace)
        .arg("--engine")
        .arg("fake")
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .arg("exec")
        .args(["--json", "--timeout", "1", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    let status = child.wait().unwrap();
    drop(stdin);
    let mut stdout = Vec::new();
    std::io::Read::read_to_end(&mut child.stdout.take().unwrap(), &mut stdout).unwrap();
    let output = Output {
        status,
        stdout,
        stderr: Vec::new(),
    };
    assert_eq!(output.status.code(), Some(1));
    let lines = lines(&output);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["type"], "result");
    assert_eq!(lines[0]["success"], false);
    assert_eq!(
        lines[0]["error"],
        "timed out waiting for the prompt on standard input"
    );
}

#[test]
fn unsuccessful_stop_reasons_fail_without_saving_the_last_message() {
    for (prompt, reason, error) in [
        ("refuse the request", "Refusal", "agent refused the request"),
        (
            "stop because of cancellation",
            "Cancelled",
            "agent turn was cancelled",
        ),
        (
            "hit the token limit",
            "MaxTokens",
            "agent stopped because the output token limit was reached",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let saved = dir.path().join("answer.md");
        let output = exec(
            dir.path(),
            &[
                "--json",
                "--output-last-message",
                saved.to_str().unwrap(),
                prompt,
            ],
        );
        assert_eq!(output.status.code(), Some(1), "{prompt}");
        let lines = lines(&output);
        assert!(
            lines
                .iter()
                .any(|line| line["event"]["TurnEnded"] == reason)
        );
        let result = lines.last().unwrap();
        assert_eq!(result["type"], "result");
        assert_eq!(result["success"], false);
        assert_eq!(result["error"], error);
        assert!(!saved.exists(), "{prompt}");
    }
}

#[test]
fn context_chars_validates_the_total_context_budget() {
    let dir = tempfile::tempdir().unwrap();
    let output = exec(
        dir.path(),
        &[
            "--context",
            "00000000-0000-0000-0000-000000000c05",
            "--context-chars",
            "99",
            "use prior context",
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("--context-chars must be between 100 and 100000")
    );
}

#[test]
fn context_recent_automatically_reuses_workspace_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let output = exec(
        dir.path(),
        &[
            "--json",
            "--context-recent",
            "3",
            "--context-query",
            "backoff",
            "use relevant prior workspace context",
        ],
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows = lines(&output);
    assert_eq!(rows.last().unwrap()["type"], "result");
    assert_eq!(rows.last().unwrap()["success"], true);
}

#[test]
fn context_recent_validates_workspace_availability_and_count() {
    let dir = tempfile::tempdir().unwrap();
    let output = exec(
        dir.path(),
        &["--json", "--context-recent", "5", "use prior context"],
    );
    assert_eq!(output.status.code(), Some(1));
    let rows = lines(&output);
    assert!(
        rows.last().unwrap()["error"]
            .as_str()
            .unwrap()
            .contains("--context-recent must be between 1 and 4")
    );
}

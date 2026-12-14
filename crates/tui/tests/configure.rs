use serde_json::Value;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output};

fn hyperlattice(dir: &Path, command: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("live")
        .arg("--config-dir")
        .arg(dir.join("config"))
        .arg("--data-dir")
        .arg(dir.join("data"))
        .arg(command)
        .args(args)
        .output()
        .unwrap()
}

fn write_codex_rollout(dir: &Path) {
    let workspace = dir.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let day = dir.join("data/accounts/codex-main/sessions/2026/11/29");
    std::fs::create_dir_all(&day).unwrap();
    let path = day.join("rollout-2026-11-29T10-00-00-native-config.jsonl");
    let mut file = std::fs::File::create(path).unwrap();
    for line in [
        serde_json::json!({
            "type": "session_meta",
            "payload": {"id": "native-config", "cwd": workspace}
        }),
        serde_json::json!({
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "remember these settings"}]
            }
        }),
        serde_json::json!({
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "done"}]
            }
        }),
    ] {
        writeln!(file, "{line}").unwrap();
    }
    std::fs::write(
        dir.join("data/accounts/codex-main/session_index.jsonl"),
        r#"{"id":"native-config","thread_name":"Remember settings"}"#,
    )
    .unwrap();
}

fn json_row(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn configure_updates_and_reloads_live_session_settings() {
    let dir = tempfile::tempdir().unwrap();
    write_codex_rollout(dir.path());

    let sessions = hyperlattice(dir.path(), "sessions", &["--json"]);
    assert!(
        sessions.status.success(),
        "{}",
        String::from_utf8_lossy(&sessions.stderr)
    );
    let stdout = String::from_utf8(sessions.stdout).unwrap();
    let session = stdout
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|row| row["title"] == "Remember settings")
        .unwrap()["session"]
        .as_str()
        .unwrap()
        .to_owned();

    let output = hyperlattice(
        dir.path(),
        "configure",
        &[
            &session,
            "--model",
            "gpt-5.5",
            "--effort",
            "high",
            "--mode",
            "agent",
            "--permission",
            "full-access",
            "--fast",
            "--json",
        ],
    );
    let row = json_row(&output);
    assert_eq!(row["session"], session);
    assert_eq!(row["provider"], "codex");
    assert_eq!(row["model"], "gpt-5.5");
    assert_eq!(row["effort"], "high");
    assert_eq!(row["mode"], "agent");
    assert_eq!(row["permission"], "full-access");
    assert_eq!(row["fast"], true);
    assert!(dir.path().join("data/session-configs.json").is_file());

    let output = hyperlattice(dir.path(), "configure", &[&session, "--json"]);
    let row = json_row(&output);
    assert_eq!(row["model"], "gpt-5.5");
    assert_eq!(row["effort"], "high");
    assert_eq!(row["mode"], "agent");
    assert_eq!(row["permission"], "full-access");
    assert_eq!(row["fast"], true);

    let output = hyperlattice(dir.path(), "configure", &[&session]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let fields: Vec<&str> = stdout.trim_end().split('\t').collect();
    assert_eq!(fields.len(), 8, "{stdout}");
    assert_eq!(fields[0], session);
    assert_eq!(fields[2], "codex");
    assert_eq!(fields[3], "gpt-5.5");
    assert_eq!(fields[7], "true");
}

#[test]
fn configure_rejects_blank_settings_and_unknown_sessions() {
    let dir = tempfile::tempdir().unwrap();
    write_codex_rollout(dir.path());

    let output = hyperlattice(dir.path(), "configure", &["@last", "--model", " "]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("--model cannot be empty"), "{stderr}");

    let output = hyperlattice(
        dir.path(),
        "configure",
        &["00000000-0000-0000-0000-000000000001"],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("no session matches"), "{stderr}");
}

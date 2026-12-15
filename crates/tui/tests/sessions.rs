use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output};

fn sessions(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("fake")
        .arg("--config-dir")
        .arg(dir.join("config"))
        .arg("--data-dir")
        .arg(dir.join("data"))
        .arg("sessions")
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn sessions_lists_imported_chats_as_json_lines() {
    let dir = tempfile::tempdir().unwrap();
    let output = sessions(dir.path(), &["--json", "--account", "codex"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 8, "{stdout}");
    assert_eq!(rows[0]["session"], "00000000-0000-0000-0000-000000000c06");
    assert_eq!(rows[0]["title"], "Workspace");
    assert_eq!(rows[0]["account"], "codex-work");
    assert_eq!(rows[0]["provider"], "codex");
    assert_eq!(rows[0]["project_name"], "hyperlattice");
    assert!(rows[0]["project_root"].is_string());
    assert_eq!(rows[0]["archived"], false);
    assert!(rows.iter().all(|row| row["cwd"].is_string()));
    assert!(rows.iter().all(|row| row["updated_at"].is_string()));
    assert!(rows.iter().all(|row| row["provider"] == "codex"));
}

#[test]
fn live_sessions_title_codex_imports_after_shell_and_image_preambles() {
    let dir = tempfile::tempdir().unwrap();
    let day = dir
        .path()
        .join("data/accounts/codex-main/sessions/2026/11/29");
    std::fs::create_dir_all(&day).unwrap();
    std::fs::write(
        day.join("rollout-2026-11-29T10-00-00-shell.jsonl"),
        concat!(
            r#"{"type":"session_meta","payload":{"id":"shell","cwd":"/code/api"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<user_shell_command>\n<command>\ncat notes.md\n</command>\n<result>\nExit code: 0\nOutput:\n</user_shell_command> ends the envelope\n</result>\n</user_shell_command>"}]}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Fix the failing login test"}]}}"#,
            "\n",
        ),
    )
    .unwrap();
    std::fs::write(
        day.join("rollout-2026-11-29T10-01-00-image.jsonl"),
        concat!(
            r#"{"type":"session_meta","payload":{"id":"image","cwd":"/code/api"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<image name=[Image #1] path=\"/tmp/shot.png\">"},{"type":"input_image","image_url":"data:image/png;base64,iVBORw0KGgo="},{"type":"input_text","text":"</image>"},{"type":"input_text","text":"Why is this button red?"}]}}"#,
            "\n",
        ),
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("live")
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .arg("sessions")
        .arg("--json")
        .arg("--account")
        .arg("codex-main")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let titles: Vec<&str> = rows
        .iter()
        .map(|row| row["title"].as_str().unwrap())
        .collect();
    assert!(titles.contains(&"Fix the failing login test"), "{titles:?}");
    assert!(titles.contains(&"Why is this button red?"), "{titles:?}");
}

#[test]
fn sessions_human_output_is_tab_separated_and_copyable() {
    let dir = tempfile::tempdir().unwrap();
    let output = sessions(dir.path(), &[]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<&str> = stdout.lines().collect();
    assert_eq!(rows.len(), 17, "{stdout}");
    let first: Vec<&str> = rows[0].split('\t').collect();
    assert_eq!(
        first,
        [
            "00000000-0000-0000-0000-000000000c06",
            "codex-work",
            "Workspace"
        ]
    );
    assert!(rows.iter().all(|row| row.split('\t').count() == 3));
}

#[test]
fn sessions_filters_by_project_name() {
    let dir = tempfile::tempdir().unwrap();
    let output = sessions(dir.path(), &["--json", "--project", "api"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 3, "{stdout}");
    assert_eq!(rows[0]["title"], "fix-auth-bug");
    assert!(
        rows.iter()
            .all(|row| row["project"] == "00000000-0000-0000-0000-0000000000b1")
    );
}

#[test]
fn sessions_rejects_blank_account_and_project_selectors() {
    let dir = tempfile::tempdir().unwrap();
    for (flag, message) in [
        ("--account", "--account cannot be empty"),
        ("--project", "--project cannot be empty"),
    ] {
        let output = sessions(dir.path(), &[flag, ""]);
        assert_eq!(output.status.code(), Some(1), "{flag}");
        assert!(output.stdout.is_empty(), "{flag}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains(message), "{flag}: {stderr}");
    }
}

#[test]
fn sessions_rejects_an_unknown_project() {
    let dir = tempfile::tempdir().unwrap();
    let output = sessions(dir.path(), &["--project", "missing"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("no project matches"), "{stderr}");
}

#[test]
fn sessions_searches_transcript_contents() {
    let dir = tempfile::tempdir().unwrap();
    let output = sessions(dir.path(), &["--json", "--search", "split the db module"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 1, "{stdout}");
    assert_eq!(rows[0]["session"], "00000000-0000-0000-0000-000000000c02");
    assert!(rows[0]["matches"].as_u64().unwrap() > 0);

    for query in ["definitely-not-present", "UserMessage"] {
        let output = sessions(dir.path(), &["--search", query]);
        assert_eq!(output.status.code(), Some(0), "{query}");
        assert!(output.stdout.is_empty(), "{query}");
    }
}

#[test]
fn limited_snippets_are_the_newest_matching_sessions() {
    let dir = tempfile::tempdir().unwrap();
    // Five fixture sessions match. The newest session overall does not.
    let output = sessions(
        dir.path(),
        &["--json", "--search", "the", "--snippets", "--limit", "1"],
    );
    assert!(output.status.success(), "{output:?}");
    let row: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(row["session"], "00000000-0000-0000-0000-000000000c01");
    assert_eq!(row["snippet"], "add retry to the token refresh");
}

#[test]
fn sessions_rejects_blank_searches_and_invalid_job_counts() {
    let dir = tempfile::tempdir().unwrap();
    let output = sessions(dir.path(), &["--search", " "]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("--search cannot be empty"), "{stderr}");

    let output = sessions(dir.path(), &["--search", "db", "--jobs", "0"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("--jobs must be between 1 and 32"),
        "{stderr}"
    );
}

#[test]
fn sessions_filters_by_recency_and_limit() {
    let dir = tempfile::tempdir().unwrap();
    let output = sessions(dir.path(), &["--json", "--since", "1h"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2, "{stdout}");
    assert_eq!(rows[0]["title"], "Workspace");
    assert_eq!(rows[1]["title"], "fix-auth-bug");

    let output = sessions(dir.path(), &["--json", "--limit", "1"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 1, "{stdout}");
    assert_eq!(rows[0]["title"], "Workspace");
}

#[test]
fn sessions_rejects_invalid_recency_filters() {
    let dir = tempfile::tempdir().unwrap();
    for value in ["yesterday-ish", "1日", "9223372036854775807d", "100000000d"] {
        let output = sessions(dir.path(), &["--since", value]);
        assert_eq!(output.status.code(), Some(1), "{value}");
        assert!(output.stdout.is_empty(), "{value}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("invalid --since"), "{value}: {stderr}");
    }

    let output = sessions(dir.path(), &["--limit", "0"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("--limit must be at least 1"), "{stderr}");
}

#[test]
fn sessions_rejects_an_unknown_account() {
    let dir = tempfile::tempdir().unwrap();
    let output = sessions(dir.path(), &["--json", "--account", "missing"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("no account matches"), "{stderr}");
}

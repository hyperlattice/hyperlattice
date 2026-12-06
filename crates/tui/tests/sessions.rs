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

fn command(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("fake")
        .arg("--config-dir")
        .arg(dir.join("config"))
        .arg("--data-dir")
        .arg(dir.join("data"))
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

    let output = sessions(dir.path(), &["--json", "--since", "2h", "--before", "30m"]);
    assert_eq!(output.status.code(), Some(0));
    let rows: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["title"], "refactor-db");

    let output = sessions(dir.path(), &["--json", "--project", "api"]);
    let rows: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let cutoff = rows
        .iter()
        .find(|row| row["title"] == "refactor-db")
        .unwrap()["updated_at"]
        .as_str()
        .unwrap()
        .to_owned();
    let output = sessions(dir.path(), &["--json", "--before", &cutoff]);
    let rows: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        rows.iter().all(|row| row["title"] != "refactor-db"),
        "{rows:?}"
    );
    let output = sessions(dir.path(), &["--json", "--since", &cutoff]);
    let rows: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        rows.iter().any(|row| row["title"] == "refactor-db"),
        "{rows:?}"
    );
    let output = sessions(dir.path(), &["--since", "30m", "--before", "2h"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("--since must not be after --before")
    );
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

#[test]
fn session_tags_filter_and_appear_in_session_json() {
    let dir = tempfile::tempdir().unwrap();
    let output = sessions(dir.path(), &["--json", "--limit", "1"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let row: Value = serde_json::from_str(stdout.lines().next().unwrap()).unwrap();
    let session = row["session"].as_str().unwrap();

    for tag in ["release", "reviewed"] {
        let output = command(dir.path(), &["tag", session, tag]);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let output = command(dir.path(), &["tag", session, "release"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("already has tag"), "{stdout}");

    let output = sessions(dir.path(), &["--json", "--tag", "release"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 1, "{stdout}");
    assert_eq!(rows[0]["session"], session);
    assert_eq!(rows[0]["tags"], serde_json::json!(["release", "reviewed"]));

    let output = sessions(
        dir.path(),
        &["--json", "--tag", "release", "--tag", "reviewed"],
    );
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1, "{stdout}");

    let output = command(dir.path(), &["untag", session, "reviewed"]);
    assert_eq!(output.status.code(), Some(0));
    let output = sessions(
        dir.path(),
        &["--json", "--tag", "release", "--tag", "reviewed"],
    );
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stdout.is_empty());

    let output = command(dir.path(), &["tag", session, "abcdefghijklmnopqrstuvwxy"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("tags must be at most 24"), "{stderr}");
}

#[test]
fn session_pins_filter_and_appear_in_session_json() {
    let dir = tempfile::tempdir().unwrap();
    let output = sessions(dir.path(), &["--json", "--limit", "1"]);
    let first: serde_json::Value =
        serde_json::from_slice(output.stdout.split(|b| *b == b'\n').next().unwrap()).unwrap();
    let session = first["session"].as_str().unwrap();
    assert_eq!(first["pinned"], false);

    let output = command(dir.path(), &["pin", session]);
    assert_eq!(output.status.code(), Some(0));
    let output = command(dir.path(), &["pin", session]);
    assert_eq!(output.status.code(), Some(0));
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("already pinned")
    );

    let output = sessions(dir.path(), &["--json", "--pinned"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    assert!(stdout.contains(session), "{stdout}");
    assert!(stdout.contains("\"pinned\":true"), "{stdout}");

    let output = command(dir.path(), &["unpin", session]);
    assert_eq!(output.status.code(), Some(0));
    let output = sessions(dir.path(), &["--json", "--pinned"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stdout.is_empty());

    let output = command(dir.path(), &["unpin", session]);
    assert_eq!(output.status.code(), Some(0));
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("not pinned")
    );
}

#[test]
fn session_notes_filter_and_appear_in_session_json() {
    let dir = tempfile::tempdir().unwrap();
    let output = sessions(dir.path(), &["--json", "--limit", "1"]);
    let first: serde_json::Value =
        serde_json::from_slice(output.stdout.split(|b| *b == b'\n').next().unwrap()).unwrap();
    let session = first["session"].as_str().unwrap();
    assert!(first["note"].is_null());

    let output = command(
        dir.path(),
        &["note", session, "investigate flaky Retry backoff"],
    );
    assert_eq!(output.status.code(), Some(0));
    let output = sessions(dir.path(), &["--json", "--note", "retry backoff"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    assert!(stdout.contains(session), "{stdout}");
    assert!(
        stdout.contains("investigate flaky Retry backoff"),
        "{stdout}"
    );

    let output = sessions(dir.path(), &["--json", "--note", "missing"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stdout.is_empty());

    let output = command(dir.path(), &["unnote", session]);
    assert_eq!(output.status.code(), Some(0));
    let output = sessions(dir.path(), &["--json", "--note", "retry"]);
    assert!(output.stdout.is_empty());
}

#[test]
fn sessions_can_print_only_ids_for_scripts() {
    let dir = tempfile::tempdir().unwrap();
    let output = sessions(dir.path(), &["--ids", "--limit", "2"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<_> = stdout.lines().collect();
    assert_eq!(rows.len(), 2, "{stdout}");
    assert!(rows.iter().all(|row| uuid::Uuid::parse_str(row).is_ok()));
}

#[test]
fn sessions_can_list_only_archived_rows() {
    let dir = tempfile::tempdir().unwrap();
    let output = sessions(dir.path(), &["--archived-only", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stdout.is_empty());
    let conflict = sessions(dir.path(), &["--archived-only", "--archived"]);
    assert_eq!(conflict.status.code(), Some(2));
}

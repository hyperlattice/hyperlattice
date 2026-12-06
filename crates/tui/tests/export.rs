use std::path::Path;
use std::process::{Command, Output};

fn export_all(dir: &Path, output_dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("fake")
        .arg("--config-dir")
        .arg(dir.join("config"))
        .arg("--data-dir")
        .arg(dir.join("data"))
        .arg("export-all")
        .arg(output_dir)
        .args(args)
        .output()
        .unwrap()
}

fn live(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--config-dir")
        .arg(dir.join("config"))
        .arg("--data-dir")
        .arg(dir.join("data"))
        .args(args)
        .output()
        .unwrap()
}

fn write_long_codex_transcript(dir: &Path) {
    let day = dir.join("data/accounts/codex-main/sessions/2026/01/01");
    std::fs::create_dir_all(&day).unwrap();
    let mut text = String::from(
        r#"{"type":"session_meta","payload":{"id":"long-session","cwd":"/code/api"}}
"#,
    );
    for turn in 0..1300 {
        text.push_str(&format!(
            "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"user-turn-{turn:04}\"}}]}}}}\n{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"assistant-turn-{turn:04}\"}}]}}}}\n"
        ));
    }
    std::fs::write(day.join("rollout-2026-01-01T00-00-00.jsonl"), text).unwrap();
}

fn write_secret_codex_transcript(dir: &Path) {
    let day = dir.join("data/accounts/codex-main/sessions/2026/01/01");
    std::fs::create_dir_all(&day).unwrap();
    std::fs::write(
        day.join("rollout-2026-01-01T00-00-01.jsonl"),
        r#"{"type":"session_meta","payload":{"id":"secret-session","cwd":"/code/sk-ant-abcdefghijklmnopqrstuvwxyz"}}
{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"remember sk-ant-abcdefghijklmnopqrstuvwxyz"}]}}
{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"use sk-ant-abcdefghijklmnopqrstuvwxyz"}]}}
"#,
    )
    .unwrap();
}

fn assert_complete_jsonl_transcript(content: &str) {
    for needle in ["user-turn-0005", "user-turn-0600", "user-turn-1299"] {
        assert_eq!(content.matches(needle).count(), 1, "{needle}: {content}");
    }
    let first = content.find("user-turn-0005").unwrap();
    let middle = content.find("user-turn-0600").unwrap();
    let last = content.find("user-turn-1299").unwrap();
    assert!(first < middle && middle < last);
}

fn export(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("fake")
        .arg("--config-dir")
        .arg(dir.join("config"))
        .arg("--data-dir")
        .arg(dir.join("data"))
        .arg("export")
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn export_writes_markdown_html_and_jsonl_transcripts() {
    let dir = tempfile::tempdir().unwrap();
    let session = "00000000-0000-0000-0000-000000000c02";
    for (name, expected) in [
        ("transcript.md", "split the db module"),
        ("transcript.html", "split the db module"),
        ("transcript.jsonl", "split the db module"),
    ] {
        let output_path = dir.path().join(name);
        let output = export(dir.path(), &[session, output_path.to_str().unwrap()]);
        assert_eq!(output.status.code(), Some(0));
        let content = std::fs::read_to_string(&output_path).unwrap();
        assert!(content.contains(expected), "{name}: {content}");
    }
}

#[test]
fn export_rejects_unknown_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let output_path = dir.path().join("transcript.md");
    let output = export(
        dir.path(),
        &[
            "00000000-0000-0000-0000-00000000dead",
            output_path.to_str().unwrap(),
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(!output_path.exists());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("no session matches"), "{stderr}");
}

#[test]
fn export_at_last_selects_the_newest_session() {
    let dir = tempfile::tempdir().unwrap();
    let output_path = dir.path().join("latest.md");
    let output = export(dir.path(), &["@last", output_path.to_str().unwrap()]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Workspace"), "{stdout}");
    assert!(output_path.exists());
}

#[test]
fn export_all_writes_every_session_as_json_lines() {
    let dir = tempfile::tempdir().unwrap();
    let output_dir = dir.path().join("backup");
    let output = export_all(dir.path(), &output_dir, &["--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<serde_json::Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 17, "{stdout}");
    assert_eq!(rows[0]["session"], "00000000-0000-0000-0000-000000000c06");
    assert_eq!(rows[0]["title"], "Workspace");
    assert_eq!(rows[0]["format"], "markdown");
    assert!(rows.iter().all(|row| row["bytes"].as_u64().unwrap() > 0));
    assert_eq!(std::fs::read_dir(&output_dir).unwrap().count(), 17);
    assert!(Path::new(rows[0]["path"].as_str().unwrap()).exists());
}

#[test]
fn export_all_can_be_limited_to_explicit_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let output_dir = dir.path().join("backup");
    let first = "00000000-0000-0000-0000-000000000c01";
    let second = "00000000-0000-0000-0000-000000000c02";
    let output = export_all(
        dir.path(),
        &output_dir,
        &[first, second, "--json", "--jobs", "2"],
    );
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 2, "{stdout}");
    assert_eq!(std::fs::read_dir(&output_dir).unwrap().count(), 2);

    let output = export_all(dir.path(), &output_dir, &["not-a-session"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("invalid session id"), "{stderr}");
}

#[test]
fn export_all_filters_by_project_and_rejects_unknown_projects() {
    let dir = tempfile::tempdir().unwrap();
    let output_dir = dir.path().join("backup");
    let output = export_all(dir.path(), &output_dir, &["--project", "api"]);
    assert_eq!(output.status.code(), Some(0));
    let files = std::fs::read_dir(&output_dir).unwrap().count();
    assert_eq!(files, 3);

    let output = export_all(dir.path(), &output_dir, &["--project", "missing"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("no project matches missing"), "{stderr}");
}

#[test]
fn export_all_rejects_missing_sessions_and_invalid_job_counts() {
    let dir = tempfile::tempdir().unwrap();
    let output_dir = dir.path().join("backup");
    let missing = "00000000-0000-0000-0000-00000000ffff";
    let output = export_all(dir.path(), &output_dir, &[missing]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("no session matches"), "{stderr}");

    let output = export_all(dir.path(), &output_dir, &["--jobs", "0"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("--jobs must be between 1 and 32"),
        "{stderr}"
    );
}

#[test]
fn export_all_filters_by_recency_and_limit() {
    let dir = tempfile::tempdir().unwrap();
    let output_dir = dir.path().join("backup");
    let output = export_all(dir.path(), &output_dir, &["--json", "--since", "1h"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<serde_json::Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2, "{stdout}");
    assert_eq!(rows[0]["title"], "Workspace");
    assert_eq!(rows[1]["title"], "fix-auth-bug");
    assert_eq!(std::fs::read_dir(&output_dir).unwrap().count(), 2);

    let limited_dir = dir.path().join("limited");
    let output = export_all(dir.path(), &limited_dir, &["--json", "--limit", "1"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    assert_eq!(std::fs::read_dir(&limited_dir).unwrap().count(), 1);

    for value in ["bad", "1日", "9223372036854775807d", "100000000d"] {
        let output = export_all(dir.path(), &dir.path().join("bad"), &["--since", value]);
        assert_eq!(output.status.code(), Some(1), "{value}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("invalid --since"), "{value}: {stderr}");
    }
}

#[test]
fn export_all_honors_the_requested_format() {
    let dir = tempfile::tempdir().unwrap();
    let output_dir = dir.path().join("backup");
    let output = export_all(dir.path(), &output_dir, &["--format", "html"]);
    assert_eq!(output.status.code(), Some(0));
    let files: Vec<_> = std::fs::read_dir(&output_dir).unwrap().collect();
    assert_eq!(files.len(), 17);
    assert!(files.iter().all(|file| {
        file.as_ref()
            .unwrap()
            .path()
            .extension()
            .is_some_and(|extension| extension == "html")
    }));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 17);
    assert!(stdout.lines().all(|line| line.split('\t').count() == 2));
}

#[test]
fn export_format_overrides_the_output_extension() {
    let dir = tempfile::tempdir().unwrap();
    let session = "00000000-0000-0000-0000-000000000c02";
    let output_path = dir.path().join("transcript.md");
    let output = export(
        dir.path(),
        &[session, output_path.to_str().unwrap(), "--format", "jsonl"],
    );
    assert_eq!(output.status.code(), Some(0));
    let content = std::fs::read_to_string(&output_path).unwrap();
    assert!(
        content.lines().all(|line| line.starts_with('{')),
        "{content}"
    );

    let output = export(dir.path(), &[session, "-", "--format", "html"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.contains("<html") || stdout.contains("<!doctype"),
        "{stdout}"
    );
}

#[test]
fn export_dash_writes_markdown_to_stdout() {
    let dir = tempfile::tempdir().unwrap();
    let output = export(dir.path(), &["00000000-0000-0000-0000-000000000c02", "-"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("split the db module"), "{stdout}");
    assert!(!stdout.starts_with("Exported"), "{stdout}");
}

#[test]
fn exports_and_search_include_early_turns_from_long_live_transcripts() {
    let dir = tempfile::tempdir().unwrap();
    write_long_codex_transcript(dir.path());
    let output = live(dir.path(), &["sessions", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<serde_json::Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 1, "{stdout}");
    let session = rows[0]["session"].as_str().unwrap().to_owned();

    let single = dir.path().join("single.jsonl");
    let output = live(
        dir.path(),
        &[
            "export",
            &session,
            single.to_str().unwrap(),
            "--format",
            "jsonl",
        ],
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_complete_jsonl_transcript(&std::fs::read_to_string(&single).unwrap());

    let backup = dir.path().join("backup");
    let output = live(
        dir.path(),
        &[
            "export-all",
            backup.to_str().unwrap(),
            &session,
            "--format",
            "jsonl",
            "--json",
        ],
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let row: serde_json::Value = serde_json::from_str(stdout.lines().next().unwrap()).unwrap();
    assert_complete_jsonl_transcript(
        &std::fs::read_to_string(row["path"].as_str().unwrap()).unwrap(),
    );

    let output = live(
        dir.path(),
        &["sessions", "--json", "--search", "user-turn-0005"],
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
}

#[test]
fn export_redacts_secrets_without_poisoning_the_cache() {
    let dir = tempfile::tempdir().unwrap();
    write_secret_codex_transcript(dir.path());
    let output = live(dir.path(), &["sessions", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let row: serde_json::Value = serde_json::from_str(stdout.lines().next().unwrap()).unwrap();
    let session = row["session"].as_str().unwrap().to_owned();
    let secret = "sk-ant-abcdefghijklmnopqrstuvwxyz";

    let plain_path = dir.path().join("plain.md");
    let output = live(
        dir.path(),
        &["export", &session, plain_path.to_str().unwrap()],
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        std::fs::read_to_string(&plain_path)
            .unwrap()
            .contains(secret)
    );

    let redacted_path = dir.path().join("redacted.md");
    let output = live(
        dir.path(),
        &[
            "export",
            &session,
            redacted_path.to_str().unwrap(),
            "--redact",
        ],
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let redacted = std::fs::read_to_string(&redacted_path).unwrap();
    assert!(!redacted.contains(secret), "{redacted}");
    assert!(redacted.contains("[redacted]"), "{redacted}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(!stdout.contains(secret), "{stdout}");

    let backup = dir.path().join("backup");
    let output = live(
        dir.path(),
        &["export-all", backup.to_str().unwrap(), &session, "--redact"],
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let file = std::fs::read_dir(&backup)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let name = file.file_name().unwrap().to_string_lossy();
    assert!(!name.contains("sk-ant"), "{name}");
    assert!(!name.contains("abcdefghijklmnopqrstuvwxyz"), "{name}");
    let redacted = std::fs::read_to_string(file).unwrap();
    assert!(!redacted.contains(secret), "{redacted}");
    assert!(redacted.contains("[redacted]"), "{redacted}");
}

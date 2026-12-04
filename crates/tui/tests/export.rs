use std::path::Path;
use std::process::{Command, Output};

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

use std::path::Path;
use std::process::{Command, Output};

fn hyperlattice(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .current_dir(dir)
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
fn snippets_add_list_show_and_remove() {
    let dir = tempfile::tempdir().unwrap();
    let output = hyperlattice(
        dir.path(),
        &["snippet", "add", "release-check", "audit the release"],
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = hyperlattice(dir.path(), &["snippet", "show", "release-check"]);
    assert_eq!(output.stdout, b"audit the release");

    let output = hyperlattice(dir.path(), &["snippet", "list", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let row: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(row["name"], "release-check");
    assert_eq!(row["text"], "audit the release");

    let duplicate = hyperlattice(
        dir.path(),
        &["snippet", "add", "release-check", "replacement"],
    );
    assert_eq!(duplicate.status.code(), Some(1));
    let replaced = hyperlattice(
        dir.path(),
        &["snippet", "add", "release-check", "replacement", "--force"],
    );
    assert_eq!(replaced.status.code(), Some(0));
    assert_eq!(
        hyperlattice(dir.path(), &["snippet", "show", "release-check"]).stdout,
        b"replacement"
    );
    assert_eq!(
        hyperlattice(dir.path(), &["snippet", "remove", "release-check"])
            .status
            .code(),
        Some(0)
    );
    assert_eq!(
        hyperlattice(dir.path(), &["snippet", "remove", "release-check"])
            .status
            .code(),
        Some(1)
    );
}

#[test]
fn exec_loads_a_saved_snippet() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let output = hyperlattice(
        dir.path(),
        &["snippet", "add", "release-check", "fail the release audit"],
    );
    assert_eq!(output.status.code(), Some(0));
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .current_dir(&workspace)
        .arg("--engine")
        .arg("fake")
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .args(["exec", "--json", "--snippet", "release-check"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.contains("\"success\":false"),
        "snippet prompt did not reach the fake engine: {stdout}"
    );
    let missing = hyperlattice(dir.path(), &["snippet", "show", "missing"]);
    assert_eq!(missing.status.code(), Some(1));
}

#[test]
fn exec_renders_snippet_variables_and_rejects_missing_values() {
    let dir = tempfile::tempdir().unwrap();
    let add = hyperlattice(
        dir.path(),
        &[
            "snippet",
            "add",
            "release-check",
            "fail the release audit for {{scope}}",
        ],
    );
    assert_eq!(add.status.code(), Some(0));
    let output = hyperlattice(
        dir.path(),
        &[
            "exec",
            "--json",
            "--snippet",
            "release-check",
            "--var",
            "scope=crates/tui",
        ],
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains(r#""success":false"#), "{stdout}");

    let output = hyperlattice(
        dir.path(),
        &["exec", "--json", "--snippet", "release-check"],
    );
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.contains("missing snippet variable scope"),
        "{stdout}"
    );
}

#[test]
fn snippet_render_prints_substituted_text_without_running() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        hyperlattice(
            dir.path(),
            &["snippet", "add", "check", "audit {{scope}} for {{risk}}"],
        )
        .status
        .code(),
        Some(0)
    );
    let output = hyperlattice(
        dir.path(),
        &[
            "snippet",
            "render",
            "check",
            "--var",
            "scope=crates/tui",
            "--var",
            "risk=regressions",
        ],
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, b"audit crates/tui for regressions");
    let output = hyperlattice(dir.path(), &["snippet", "render", "check"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("missing snippet variable scope"),
        "{stderr}"
    );
}

use serde_json::Value;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn clipboard(dir: &Path, args: &[&str], input: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hyperlattice"));
    command
        .arg("--config-dir")
        .arg(dir.join("config"))
        .arg("--data-dir")
        .arg(dir.join("data"))
        .arg("clipboard")
        .args(args);
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(input) = input {
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
    }
    child.wait_with_output().unwrap()
}

#[test]
fn clipboard_copy_list_and_paste_share_entries_across_invocations() {
    let dir = tempfile::tempdir().unwrap();
    let output = clipboard(dir.path(), &["copy", "first entry"], None);
    assert_eq!(output.status.code(), Some(0));
    let output = clipboard(dir.path(), &["copy"], Some("second\nentry\n"));
    assert_eq!(output.status.code(), Some(0));

    let output = clipboard(dir.path(), &["list", "--json"], None);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2, "{stdout}");
    assert_eq!(rows[0]["text"], "second\nentry\n");
    assert_eq!(rows[1]["text"], "first entry");
    assert!(rows.iter().all(|row| row["id"].is_string()));
    assert!(rows.iter().all(|row| row["created_at"].is_string()));

    let output = clipboard(dir.path(), &["paste"], None);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, b"second\nentry\n");
    let output = clipboard(dir.path(), &["paste", "--index", "2"], None);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, b"first entry");
}

#[test]
fn clipboard_list_human_output_is_tab_separated_and_single_line() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        clipboard(dir.path(), &["copy", "alpha\n beta  gamma"], None)
            .status
            .code(),
        Some(0)
    );
    let output = clipboard(dir.path(), &["list"], None);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let row = stdout.lines().next().unwrap();
    let columns = row.split('\t').collect::<Vec<_>>();
    assert_eq!(columns.len(), 3, "{row}");
    assert_eq!(columns[2], "alpha beta gamma");
}

#[test]
fn clipboard_deduplicates_clears_and_validates_indices() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        clipboard(dir.path(), &["copy", "same"], None).status.code(),
        Some(0)
    );
    assert_eq!(
        clipboard(dir.path(), &["copy", "same"], None).status.code(),
        Some(0)
    );
    let output = clipboard(dir.path(), &["list", "--json"], None);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1, "{stdout}");

    let output = clipboard(dir.path(), &["paste", "--index", "0"], None);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("--index must be at least 1"), "{stderr}");

    let output = clipboard(dir.path(), &["clear"], None);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.contains("Cleared 1 clipboard history entries"),
        "{stdout}"
    );
    let output = clipboard(dir.path(), &["list"], None);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stdout.is_empty());
}

#[test]
fn clipboard_labels_are_recorded_searchable_and_deduplicated() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        clipboard(
            dir.path(),
            &["copy", "shared token", "--no-system", "--label", "laptop"],
            None
        )
        .status
        .code(),
        Some(0)
    );
    assert_eq!(
        clipboard(
            dir.path(),
            &["copy", "shared token", "--no-system", "--label", "desktop"],
            None
        )
        .status
        .code(),
        Some(0)
    );
    assert_eq!(
        clipboard(
            dir.path(),
            &["copy", "shared token", "--no-system", "--label", "desktop"],
            None
        )
        .status
        .code(),
        Some(0)
    );

    let output = clipboard(dir.path(), &["list", "--json"], None);
    assert_eq!(output.status.code(), Some(0));
    let rows: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0]["label"], "desktop");
    assert_eq!(rows[1]["label"], "laptop");

    let output = clipboard(dir.path(), &["list", "--search", "lap"], None);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("[laptop] shared token"), "{stdout}");
    assert!(!stdout.contains("[desktop]"), "{stdout}");

    let output = clipboard(dir.path(), &["list", "--label", "LAPTOP"], None);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("[laptop]"), "{stdout}");
    assert!(!stdout.contains("[desktop]"), "{stdout}");
    assert_eq!(
        clipboard(dir.path(), &["list", "--label", ""], None)
            .status
            .code(),
        Some(1)
    );

    let invalid = clipboard(
        dir.path(),
        &["copy", "bad", "--no-system", "--label", "bad\tlabel"],
        None,
    );
    assert_eq!(invalid.status.code(), Some(1));
    assert!(
        String::from_utf8(invalid.stderr)
            .unwrap()
            .contains("clipboard labels")
    );
}

#[test]
fn clipboard_rejects_empty_input_and_zero_limit() {
    let dir = tempfile::tempdir().unwrap();
    let output = clipboard(dir.path(), &["copy"], Some(""));
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("clipboard text cannot be empty"),
        "{stderr}"
    );

    let output = clipboard(dir.path(), &["list", "--limit", "0"], None);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("--limit must be at least 1"), "{stderr}");
}

#[test]
fn clipboard_search_filters_lists_and_selects_paste_entries() {
    let dir = tempfile::tempdir().unwrap();
    for text in ["plain note", "release checklist", "second release note"] {
        assert_eq!(
            clipboard(dir.path(), &["copy", text], None).status.code(),
            Some(0)
        );
    }

    let output = clipboard(dir.path(), &["list", "--json", "--search", "RELEASE"], None);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2, "{stdout}");
    assert_eq!(rows[0]["text"], "second release note");
    assert_eq!(rows[1]["text"], "release checklist");

    let output = clipboard(dir.path(), &["paste", "--search", "release check"], None);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, b"release checklist");

    let output = clipboard(dir.path(), &["paste", "--search", "missing"], None);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("no clipboard history entry matches"),
        "{stderr}"
    );
}

#[test]
fn clipboard_clear_can_keep_newest_entries() {
    let dir = tempfile::tempdir().unwrap();
    for text in ["first", "second", "third"] {
        assert_eq!(
            clipboard(dir.path(), &["copy", text], None).status.code(),
            Some(0)
        );
    }
    let output = clipboard(dir.path(), &["clear", "--keep", "2"], None);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.contains("Cleared 1 clipboard history entries"),
        "{stdout}"
    );
    let output = clipboard(dir.path(), &["list", "--json"], None);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2, "{stdout}");
    assert_eq!(rows[0]["text"], "third");
    assert_eq!(rows[1]["text"], "second");
}

#[test]
fn clipboard_copy_can_skip_history_or_system_clipboard() {
    let dir = tempfile::tempdir().unwrap();
    let output = clipboard(dir.path(), &["copy", "history only", "--no-system"], None);
    assert_eq!(output.status.code(), Some(0));
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = clipboard(dir.path(), &["list", "--json"], None);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("history only"), "{stdout}");

    let output = clipboard(dir.path(), &["copy", "system only", "--no-history"], None);
    assert_eq!(output.status.code(), Some(0));
    let output = clipboard(dir.path(), &["list", "--json"], None);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(!stdout.contains("system only"), "{stdout}");
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
}

#[test]
fn clipboard_remove_deletes_entries_by_index_or_search() {
    let dir = tempfile::tempdir().unwrap();
    for text in ["plain note", "release checklist", "second release note"] {
        assert_eq!(
            clipboard(dir.path(), &["copy", text], None).status.code(),
            Some(0)
        );
    }

    let output = clipboard(dir.path(), &["remove", "--search", "RELEASE CHECK"], None);
    assert_eq!(output.status.code(), Some(0));
    let output = clipboard(dir.path(), &["paste", "--search", "release check"], None);
    assert_eq!(output.status.code(), Some(1));

    let output = clipboard(dir.path(), &["remove", "--index", "2"], None);
    assert_eq!(output.status.code(), Some(0));
    let output = clipboard(dir.path(), &["list", "--json"], None);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    assert!(stdout.contains("second release note"), "{stdout}");

    let output = clipboard(dir.path(), &["remove", "--index", "1"], None);
    assert_eq!(output.status.code(), Some(0));
    let output = clipboard(dir.path(), &["list"], None);
    assert!(output.stdout.is_empty());

    for args in [
        vec!["remove"],
        vec!["remove", "--index", "0"],
        vec!["remove", "--search", "missing"],
    ] {
        let output = clipboard(dir.path(), &args, None);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
    }
}

#[test]
fn clipboard_watch_validates_its_interval_before_touching_the_system_clipboard() {
    let dir = tempfile::tempdir().unwrap();
    for interval in ["1", "60001"] {
        let output = clipboard(
            dir.path(),
            &["watch", "--once", "--interval-ms", interval],
            None,
        );
        assert_eq!(output.status.code(), Some(1));
        assert!(
            String::from_utf8(output.stderr)
                .unwrap()
                .contains("--interval-ms must be between 50 and 60000")
        );
    }
}

#[test]
fn clipboard_watch_validates_labels_before_touching_the_system_clipboard() {
    let dir = tempfile::tempdir().unwrap();
    let output = clipboard(
        dir.path(),
        &["watch", "--once", "--label", "bad\tlabel"],
        None,
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("clipboard labels")
    );
}

#[test]
fn clipboard_watch_validates_exclusion_files_before_touching_the_system_clipboard() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing-exclusions.txt");
    let output = clipboard(
        dir.path(),
        &[
            "watch",
            "--once",
            "--exclude-file",
            missing.to_str().unwrap(),
        ],
        None,
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("could not read")
    );
}

#[test]
fn clipboard_send_and_receive_use_ssh_stdin_and_stdout() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.path().join("ssh-log");
    let stdin_capture = dir.path().join("ssh-stdin");
    std::fs::write(
        bin.join("ssh"),
        format!(
            "#!/bin/sh
echo ssh \"$@\" >> {}
case \"$*\" in
  *'clipboard paste'*) printf remote-text ;;
  *) cat > {} ;;
esac
",
            log.display(),
            stdin_capture.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(
        clipboard(dir.path(), &["copy", "local text"], None)
            .status
            .code(),
        Some(0)
    );
    let path = std::env::var_os("PATH").unwrap_or_default();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
            .arg("--config-dir")
            .arg(dir.path().join("config"))
            .arg("--data-dir")
            .arg(dir.path().join("data"))
            .arg("clipboard")
            .args(args)
            .env(
                "PATH",
                format!("{}:{}", bin.display(), path.to_string_lossy()),
            )
            .output()
            .unwrap()
    };
    let output = run(&["send", "ubuntu@example.com", "--port", "2222"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&stdin_capture).unwrap(),
        "local text"
    );

    let output = run(&["receive", "ubuntu@example.com", "--no-system"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let list = clipboard(dir.path(), &["list", "--json"], None);
    let stdout = String::from_utf8(list.stdout).unwrap();
    assert!(stdout.contains("remote-text"), "{stdout}");
    let ssh_log = std::fs::read_to_string(&log).unwrap();
    assert!(ssh_log.contains("-p 2222"), "{ssh_log}");
    assert!(ssh_log.contains("clipboard copy --no-system"), "{ssh_log}");
    assert!(ssh_log.contains("clipboard paste"), "{ssh_log}");
}

#[test]
fn clipboard_clear_rejects_invalid_age_values() {
    let dir = tempfile::tempdir().unwrap();
    let output = clipboard(dir.path(), &["clear", "--older-than", "0d"], None);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("invalid --older-than")
    );
}

#[test]
fn clipboard_history_exports_and_imports_portably() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        clipboard(dir.path(), &["copy", "portable entry"], None)
            .status
            .code(),
        Some(0)
    );
    let backup = dir.path().join("clipboard.jsonl");
    let output = clipboard(dir.path(), &["export", backup.to_str().unwrap()], None);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        clipboard(dir.path(), &["clear"], None).status.code(),
        Some(0)
    );
    assert_eq!(clipboard(dir.path(), &["list"], None).stdout, b"");
    let output = clipboard(dir.path(), &["import", backup.to_str().unwrap()], None);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "Imported 1 clipboard history entries; skipped 0 duplicates.\n"
    );
    assert_eq!(
        clipboard(dir.path(), &["paste"], None).stdout,
        b"portable entry"
    );
    let output = clipboard(dir.path(), &["import", backup.to_str().unwrap()], None);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("Imported 0")
    );
}

#[test]
fn clipboard_import_replace_overwrites_matching_entry_ids() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        clipboard(dir.path(), &["copy", "original entry"], None)
            .status
            .code(),
        Some(0)
    );
    let backup = dir.path().join("clipboard.jsonl");
    assert_eq!(
        clipboard(dir.path(), &["export", backup.to_str().unwrap()], None)
            .status
            .code(),
        Some(0)
    );
    std::fs::write(
        &backup,
        std::fs::read_to_string(&backup)
            .unwrap()
            .replace("original entry", "restored entry"),
    )
    .unwrap();
    let output = clipboard(
        dir.path(),
        &["import", backup.to_str().unwrap(), "--replace"],
        None,
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        clipboard(dir.path(), &["paste"], None).stdout,
        b"restored entry"
    );
}

#[test]
fn clipboard_send_all_streams_history_to_remote_import() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        clipboard(dir.path(), &["copy", "one"], None).status.code(),
        Some(0)
    );
    assert_eq!(
        clipboard(dir.path(), &["copy", "two"], None).status.code(),
        Some(0)
    );
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.path().join("ssh-log");
    let payload = dir.path().join("ssh-payload");
    std::fs::write(
        bin.join("ssh"),
        format!(
            "#!/bin/sh\necho ssh \"$@\" >> {}\ncat > {}\n",
            log.display(),
            payload.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .env(
            "PATH",
            format!("{}:{}", bin.display(), path.to_string_lossy()),
        )
        .args(["clipboard", "send", "example.com", "--all"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        std::fs::read_to_string(log)
            .unwrap()
            .contains("clipboard import - --replace")
    );
    let payload = std::fs::read_to_string(payload).unwrap();
    assert_eq!(payload.lines().count(), 2, "{payload}");
    assert!(payload.contains("one") && payload.contains("two"));
}

#[test]
fn clipboard_receive_all_imports_remote_history() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.path().join("ssh-log");
    std::fs::write(
        bin.join("ssh"),
        format!(
            "#!/bin/sh\necho ssh \"$@\" >> {}\nprintf '%s\\n' '{}' '{}'\n",
            log.display(),
            r#"{"id":"r1","created_at":"2026-01-01T00:00:00Z","text":"remote one"}"#,
            r#"{"id":"r2","created_at":"2026-01-01T00:00:01Z","text":"remote two"}"#
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .env(
            "PATH",
            format!("{}:{}", bin.display(), path.to_string_lossy()),
        )
        .args(["clipboard", "receive", "example.com", "--all"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        std::fs::read_to_string(log)
            .unwrap()
            .contains("clipboard export -")
    );
    assert_eq!(
        clipboard(dir.path(), &["paste"], None).stdout,
        b"remote two"
    );

    let output = clipboard(dir.path(), &["export", "-"], None);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8(output.stdout).unwrap().lines().count(), 2);
}

#[test]
fn streaming_export_skips_malformed_lines() {
    let dir = tempfile::tempdir().unwrap();
    clipboard(dir.path(), &["copy", "valid-entry"], None);
    let history = dir.path().join("data/clipboard-history.jsonl");
    let mut text = std::fs::read_to_string(&history).unwrap();
    text.push_str("not json\n");
    std::fs::write(&history, text).unwrap();
    let output = clipboard(dir.path(), &["export", "-"], None);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    assert!(stdout.contains("valid-entry"), "{stdout}");
}

#[test]
fn clear_dry_run_previews_without_deleting_entries() {
    let dir = tempfile::tempdir().unwrap();
    clipboard(dir.path(), &["copy", "one"], None);
    clipboard(dir.path(), &["copy", "two"], None);
    let output = clipboard(dir.path(), &["clear", "--keep", "1", "--dry-run"], None);
    assert_eq!(output.status.code(), Some(0));
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("Would clear 1")
    );
    let list = clipboard(dir.path(), &["list"], None);
    assert_eq!(String::from_utf8(list.stdout).unwrap().lines().count(), 2);
}

#[test]
fn clipboard_incremental_send_only_transfers_new_entries() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        clipboard(dir.path(), &["copy", "one"], None).status.code(),
        Some(0)
    );
    std::thread::sleep(std::time::Duration::from_millis(2));
    assert_eq!(
        clipboard(dir.path(), &["copy", "two"], None).status.code(),
        Some(0)
    );
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let payload = dir.path().join("ssh-payload");
    std::fs::write(
        bin.join("ssh"),
        format!("#!/bin/sh\ncat > {}\n", payload.display()),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
            .arg("--config-dir")
            .arg(dir.path().join("config"))
            .arg("--data-dir")
            .arg(dir.path().join("data"))
            .env(
                "PATH",
                format!("{}:{}", bin.display(), path.to_string_lossy()),
            )
            .args(["clipboard", "send", "example.com", "--all", "--incremental"])
            .output()
            .unwrap()
    };
    let output = run();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let first = std::fs::read_to_string(&payload).unwrap();
    assert!(first.contains("one"), "{first}");
    assert!(first.contains("two"), "{first}");

    std::thread::sleep(std::time::Duration::from_millis(2));
    assert_eq!(
        clipboard(dir.path(), &["copy", "three"], None)
            .status
            .code(),
        Some(0)
    );
    let output = run();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let second = std::fs::read_to_string(&payload).unwrap();
    assert!(!second.contains("one"), "{second}");
    assert!(!second.contains("two"), "{second}");
    assert!(second.contains("three"), "{second}");
    assert!(dir.path().join("data/clipboard-sync-state.json").is_file());
}

#[test]
fn clipboard_export_since_filters_entries() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        clipboard(dir.path(), &["copy", "older"], None)
            .status
            .code(),
        Some(0)
    );
    std::thread::sleep(std::time::Duration::from_millis(2));
    assert_eq!(
        clipboard(dir.path(), &["copy", "newer"], None)
            .status
            .code(),
        Some(0)
    );
    let all = clipboard(dir.path(), &["export", "-"], None);
    let lines: Vec<Value> = String::from_utf8(all.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let first_timestamp = lines[0]["created_at"].as_str().unwrap();
    let output = clipboard(
        dir.path(),
        &["export", "-", "--since", first_timestamp],
        None,
    );
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(!stdout.contains("older"), "{stdout}");
    assert!(stdout.contains("newer"), "{stdout}");
}

#[test]
fn clipboard_incremental_receive_requests_only_new_remote_entries() {
    let dir = tempfile::tempdir().unwrap();
    let remote = dir.path().join("remote.jsonl");
    std::fs::write(
        &remote,
        concat!(
            r#"{"id":"remote-1","created_at":"2024-01-01T00:00:00Z","text":"remote one"}"#,
            "\n",
            r#"{"id":"remote-2","created_at":"2024-01-02T00:00:00Z","text":"remote two"}"#,
            "\n"
        ),
    )
    .unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.path().join("ssh-log");
    std::fs::write(
        bin.join("ssh"),
        format!(
            "#!/bin/sh\necho \"$*\" >> {}\ncat {}\n",
            log.display(),
            remote.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
            .arg("--config-dir")
            .arg(dir.path().join("config"))
            .arg("--data-dir")
            .arg(dir.path().join("data"))
            .env(
                "PATH",
                format!("{}:{}", bin.display(), path.to_string_lossy()),
            )
            .args([
                "clipboard",
                "receive",
                "example.com",
                "--all",
                "--incremental",
            ])
            .output()
            .unwrap()
    };
    let output = run();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("Received 2")
    );
    let output = run();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("Received 0")
    );
    let log = std::fs::read_to_string(log).unwrap();
    assert!(log.contains("--since 2024-01-02T00:00:00+00:00"), "{log}");
}

#[test]
fn clipboard_failed_receive_does_not_import_partial_history() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(
        bin.join("ssh"),
        concat!(
            "#!/bin/sh\n",
            "printf '%s\\n' '{\"id\":\"partial\",\"created_at\":\"2024-01-01T00:00:00Z\",\"text\":\"partial\"}'\n",
            "echo failed >&2\n",
            "exit 1\n"
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .env(
            "PATH",
            format!("{}:{}", bin.display(), path.to_string_lossy()),
        )
        .args(["clipboard", "receive", "example.com", "--all"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let list = clipboard(dir.path(), &["list", "--json"], None);
    assert!(
        list.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&list.stdout)
    );
}

#[test]
fn clipboard_sync_exchanges_incremental_history() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        clipboard(dir.path(), &["copy", "local text"], None)
            .status
            .code(),
        Some(0)
    );
    let remote = dir.path().join("remote.jsonl");
    std::fs::write(
        &remote,
        concat!(
            r#"{"id":"remote-1","created_at":"2024-01-01T00:00:00Z","text":"remote text"}"#,
            "\n"
        ),
    )
    .unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let payload = dir.path().join("sync-ssh-payload");
    let log = dir.path().join("sync-ssh-log");
    std::fs::write(
        bin.join("ssh"),
        format!(
            "#!/bin/sh\necho \"$*\" >> {}\ncase \"$*\" in\n  *'clipboard import'*) cat > {} ;;\n  *'clipboard export'*) cat {} ;;\nesac\n",
            log.display(),
            payload.display(),
            remote.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
            .arg("--config-dir")
            .arg(dir.path().join("config"))
            .arg("--data-dir")
            .arg(dir.path().join("data"))
            .env(
                "PATH",
                format!("{}:{}", bin.display(), path.to_string_lossy()),
            )
            .arg("clipboard")
            .args(args)
            .output()
            .unwrap()
    };
    let output = run(&["sync", "example.com"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("sent 1"), "{stdout}");
    assert!(stdout.contains("received 1"), "{stdout}");
    let sent = std::fs::read_to_string(&payload).unwrap();
    assert!(sent.contains("local text"), "{sent}");
    let list = clipboard(dir.path(), &["list"], None);
    let list_stdout = String::from_utf8(list.stdout).unwrap();
    assert!(list_stdout.contains("remote text"), "{list_stdout}");
    assert!(dir.path().join("data/clipboard-sync-state.json").is_file());
    let ssh_log = std::fs::read_to_string(&log).unwrap();
    assert!(ssh_log.contains("ControlMaster=auto"), "{ssh_log}");
    assert!(ssh_log.contains("ControlPersist=60"), "{ssh_log}");

    let output = run(&["sync", "example.com"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("received 0"), "{stdout}");

    let output = run(&["sync", "example.com"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("sent 0"), "{stdout}");
    assert!(stdout.contains("received 0"), "{stdout}");

    let invalid = run(&["sync", "example.com", "--watch", "--interval", "0"]);
    assert_eq!(invalid.status.code(), Some(1));
}

#[test]
fn clipboard_image_entries_round_trip_as_png_bytes() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let png = STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==")
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("pixel.png");
    std::fs::write(&image, &png).unwrap();
    let copy = clipboard(
        dir.path(),
        &["copy", "--image", image.to_str().unwrap()],
        None,
    );
    assert_eq!(
        copy.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&copy.stderr)
    );
    let paste = clipboard(dir.path(), &["paste"], None);
    assert_eq!(paste.status.code(), Some(0));
    assert_eq!(paste.stdout, png);

    let list = clipboard(dir.path(), &["list"], None);
    let list_text = String::from_utf8(list.stdout).unwrap();
    assert!(list_text.contains("image/png"), "{list_text}");
    let export = clipboard(dir.path(), &["export", "-"], None);
    let row: Value = serde_json::from_slice(&export.stdout).unwrap();
    assert_eq!(row["mime"], "image/png");
    assert!(row["data"].as_str().unwrap().len() > 20, "{row}");

    let duplicate = clipboard(
        dir.path(),
        &["copy", "--image", image.to_str().unwrap()],
        None,
    );
    assert_eq!(duplicate.status.code(), Some(0));
    let list = clipboard(dir.path(), &["list", "--json"], None);
    assert_eq!(String::from_utf8(list.stdout).unwrap().lines().count(), 1);

    std::fs::write(&image, b"not a png").unwrap();
    let invalid = clipboard(
        dir.path(),
        &["copy", "--image", image.to_str().unwrap()],
        None,
    );
    assert_eq!(invalid.status.code(), Some(1));
}

#[test]
fn clipboard_file_entries_round_trip_exact_binary_bytes() {
    let bytes = [0_u8, 159, 146, 150, 1, 2, 250, 255];
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("payload.bin");
    std::fs::write(&file, bytes).unwrap();
    let copy = clipboard(
        dir.path(),
        &["copy", "--file", file.to_str().unwrap(), "--no-system"],
        None,
    );
    assert_eq!(
        copy.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&copy.stderr)
    );

    let paste = clipboard(dir.path(), &["paste"], None);
    assert_eq!(paste.status.code(), Some(0));
    assert_eq!(paste.stdout, bytes);

    let restored = dir.path().join("restored.bin");
    let output = clipboard(
        dir.path(),
        &["paste", "--output", restored.to_str().unwrap()],
        None,
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(std::fs::read(&restored).unwrap(), bytes);
    std::fs::write(&restored, b"keep").unwrap();
    let exists = clipboard(
        dir.path(),
        &["paste", "--output", restored.to_str().unwrap()],
        None,
    );
    assert_eq!(exists.status.code(), Some(1));
    assert_eq!(std::fs::read(&restored).unwrap(), b"keep");
    let forced = clipboard(
        dir.path(),
        &["paste", "--output", restored.to_str().unwrap(), "--force"],
        None,
    );
    assert_eq!(forced.status.code(), Some(0));
    assert_eq!(std::fs::read(&restored).unwrap(), bytes);

    let list = clipboard(dir.path(), &["list"], None);
    let list_text = String::from_utf8(list.stdout).unwrap();
    assert!(list_text.contains("payload.bin"), "{list_text}");
    assert!(
        list_text.contains("application/octet-stream"),
        "{list_text}"
    );

    let export = clipboard(dir.path(), &["export", "-"], None);
    let row: Value = serde_json::from_slice(&export.stdout).unwrap();
    assert_eq!(row["mime"], "application/octet-stream");
    assert!(row["data"].as_str().unwrap().len() > 8, "{row}");
}

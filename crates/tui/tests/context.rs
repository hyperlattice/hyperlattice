use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output};

const RUN: &str = "00000000-0000-0000-0000-000000000042";

fn test_worker_id(worker: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    worker.hash(&mut hash);
    format!(
        "00000000-0000-0000-0000-{:012x}",
        hash.finish() & 0xffff_ffff_ffff
    )
}

fn context(dir: &Path, worker: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--config-dir")
        .arg(dir.join("config"))
        .arg("--data-dir")
        .arg(dir.join("data"))
        .arg("context")
        .args(args)
        .env("HYPERLATTICE_WORKER_LABEL", worker)
        .env("HYPERLATTICE_WORKER_ID", test_worker_id(worker))
        .output()
        .unwrap()
}

fn assert_ok(output: &Output) {
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn json_lines(output: &Output) -> Vec<Value> {
    String::from_utf8(output.stdout.clone())
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn context_round_trips_across_isolated_worker_processes() {
    let dir = tempfile::tempdir().unwrap();
    assert_ok(&context(
        dir.path(),
        "lead",
        &[
            "brief",
            "--run",
            RUN,
            "--set",
            "build the blackboard",
            "--constraint",
            "bounded context",
            "--verify",
            "cargo test --workspace",
        ],
    ));
    assert_ok(&context(
        dir.path(),
        "worker-a",
        &["set", "contract", "sqlite-backed", "--run", RUN],
    ));
    assert_ok(&context(
        dir.path(),
        "worker-b",
        &["set", "verification", "passing", "--run", RUN],
    ));

    let output = context(dir.path(), "reader", &["get", "contract", "--run", RUN]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"sqlite-backed\n");

    let output = context(dir.path(), "reader", &["list", "--run", RUN, "--json"]);
    assert_ok(&output);
    let rows = json_lines(&output);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["key"], "contract");
    assert!(
        rows[0]["author_worker"]
            .as_str()
            .is_some_and(|worker| !worker.is_empty())
    );
    assert_eq!(rows[1]["key"], "verification");
    assert!(
        rows[1]["author_worker"]
            .as_str()
            .is_some_and(|worker| !worker.is_empty())
    );
    assert_ne!(rows[0]["author_worker"], rows[1]["author_worker"]);

    assert_ok(&context(
        dir.path(),
        "worker-a",
        &[
            "handoff",
            "--run",
            RUN,
            "--summary",
            "store implemented",
            "--files",
            "crates/engine/src/context.rs",
            "--status",
            "blocked",
            "--question",
            "review?",
        ],
    ));

    let output = context(
        dir.path(),
        "reader",
        &["watch", "--run", RUN, "--after", "0", "--once", "--json"],
    );
    assert_ok(&output);
    let events = json_lines(&output);
    assert_eq!(events.len(), 4);
    assert_eq!(events[0]["kind"], "brief");
    assert_eq!(events[1]["kind"], "entry");
    assert_eq!(events[2]["kind"], "entry");
    assert_eq!(events[3]["kind"], "handoff");
    assert!(events.windows(2).all(|pair| {
        pair[0]["sequence"].as_u64().unwrap() < pair[1]["sequence"].as_u64().unwrap()
    }));
}

#[test]
fn unidentified_workers_do_not_overwrite_each_others_handoffs() {
    let dir = tempfile::tempdir().unwrap();
    for (summary, worker_id) in [
        ("first handoff", "00000000-0000-0000-0000-000000000001"),
        ("second handoff", "00000000-0000-0000-0000-000000000002"),
    ] {
        assert_ok(&context(
            dir.path(),
            "worker",
            &[
                "handoff",
                "--run",
                RUN,
                "--summary",
                summary,
                "--worker-id",
                worker_id,
            ],
        ));
    }
    let scope = hl_core::ContextScope::Run(RUN.parse().unwrap());
    let store = hl_engine::context::ContextStore::open(&dir.path().join("data")).unwrap();
    let handoffs = store.handoffs(scope).unwrap();
    assert_eq!(handoffs.len(), 2);
    assert_ne!(handoffs[0].worker, handoffs[1].worker);
}

#[test]
fn preamble_is_bounded_and_omits_entry_values() {
    let dir = tempfile::tempdir().unwrap();
    assert_ok(&context(
        dir.path(),
        "lead",
        &["brief", "--run", RUN, "--set", "small preamble"],
    ));
    assert_ok(&context(
        dir.path(),
        "worker-a",
        &["set", "contract", "large-value-not-injected", "--run", RUN],
    ));
    let output = context(
        dir.path(),
        "worker-b",
        &["preamble", "--run", RUN, "--max-bytes", "240"],
    );
    assert_ok(&output);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.len() <= 240, "{stdout}");
    assert!(stdout.contains("small preamble"), "{stdout}");
    assert!(stdout.contains("contract"), "{stdout}");
    assert!(!stdout.contains("large-value-not-injected"), "{stdout}");
}

#[test]
fn project_scoped_context_is_isolated_from_run_context() {
    let dir = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let project_arg = project.path().to_string_lossy().into_owned();
    assert_ok(&context(
        dir.path(),
        "worker-a",
        &["set", "shared", "project", "--project", &project_arg],
    ));
    assert_ok(&context(
        dir.path(),
        "worker-a",
        &["set", "shared", "run", "--run", RUN],
    ));

    let output = context(
        dir.path(),
        "reader",
        &["get", "shared", "--project", &project_arg],
    );
    assert_ok(&output);
    assert_eq!(output.stdout, b"project\n");
    let output = context(dir.path(), "reader", &["get", "shared", "--run", RUN]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"run\n");
}

#[cfg(unix)]
#[test]
fn symlinked_project_directory_matches_its_project_uuid() {
    let dir = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    let link = dir.path().join("linked-project");
    std::os::unix::fs::symlink(target.path(), &link).unwrap();
    let link_arg = link.to_string_lossy().into_owned();
    assert_ok(&context(
        dir.path(),
        "worker-a",
        &["set", "shared", "project", "--project", &link_arg],
    ));

    let project_id = hl_engine::history::project_id(&link).to_string();
    let output = context(
        dir.path(),
        "reader",
        &["get", "shared", "--project", &project_id],
    );
    assert_ok(&output);
    assert_eq!(output.stdout, b"project\n");
}

#[test]
fn ownership_round_trips_through_the_cli() {
    let dir = tempfile::tempdir().unwrap();
    assert_ok(&context(
        dir.path(),
        "worker-a",
        &[
            "own",
            "--run",
            RUN,
            "--glob",
            "crates/engine/**",
            "--branch",
            "worker-\u{1b}[31ma",
        ],
    ));
    assert_ok(&context(
        dir.path(),
        "worker-b",
        &[
            "own",
            "--run",
            RUN,
            "--glob",
            "crates/tui/**",
            "--glob",
            "docs/**",
        ],
    ));
    let output = context(dir.path(), "reader", &["ownership", "--run", RUN, "--json"]);
    assert_ok(&output);
    let rows = json_lines(&output);
    assert_eq!(rows.len(), 2);
    let worker_a = rows.iter().find(|row| row["label"] == "worker-a").unwrap();
    assert_eq!(worker_a["worker"], test_worker_id("worker-a"));
    assert_eq!(worker_a["branch"], "worker-\u{1b}[31ma");
    assert_eq!(worker_a["globs"][0], "crates/engine/**");
    let worker_b = rows.iter().find(|row| row["label"] == "worker-b").unwrap();
    assert_eq!(worker_b["worker"], test_worker_id("worker-b"));
    assert_eq!(worker_b["globs"][0], "crates/tui/**");
    assert_eq!(worker_b["globs"][1], "docs/**");

    let human = context(dir.path(), "reader", &["ownership", "--run", RUN]);
    assert_ok(&human);
    let stdout = String::from_utf8(human.stdout).unwrap();
    assert!(!stdout.contains('\u{1b}'), "{stdout}");
    assert!(stdout.contains('�'), "{stdout}");
    assert_eq!(stdout.lines().count(), 2, "{stdout}");
}

#[test]
fn ownership_overlaps_are_checked_and_reported() {
    let dir = tempfile::tempdir().unwrap();
    assert_ok(&context(
        dir.path(),
        "worker-a",
        &["own", "--run", RUN, "--glob", "crates/engine/**"],
    ));

    let overlapping = context(
        dir.path(),
        "worker-b",
        &["own", "--run", RUN, "--glob", "crates/engine/src/**"],
    );
    assert_ok(&overlapping);
    let stderr = String::from_utf8(overlapping.stderr).unwrap();
    assert!(stderr.contains("warning:"), "{stderr}");
    assert!(stderr.contains("crates/engine/src/**"), "{stderr}");
    assert!(stderr.contains("worker-a"), "{stderr}");

    let output = context(
        dir.path(),
        "reader",
        &[
            "overlaps",
            "--run",
            RUN,
            "--glob",
            "crates/engine/src/**",
            "--worker",
            "worker-b",
            "--json",
        ],
    );
    assert_ok(&output);
    let rows = json_lines(&output);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["worker"], test_worker_id("worker-a"));
    assert_eq!(rows[0]["label"], "worker-a");
    assert_eq!(rows[0]["owned_glob"], "crates/engine/**");
    assert_eq!(rows[0]["requested_glob"], "crates/engine/src/**");
}

#[test]
fn entry_json_list_defaults_to_previews_and_full_streams_values() {
    let dir = tempfile::tempdir().unwrap();
    let value = "x".repeat(200);
    assert_ok(&context(
        dir.path(),
        "worker-a",
        &["set", "large", value.as_str(), "--run", RUN],
    ));

    let output = context(dir.path(), "reader", &["list", "--run", RUN, "--json"]);
    assert_ok(&output);
    let rows = json_lines(&output);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["value_preview"], "x".repeat(160));
    assert!(rows[0].get("value").is_none());

    let human_full = context(dir.path(), "reader", &["list", "--run", RUN, "--full"]);
    assert_eq!(human_full.status.code(), Some(2));

    let output = context(
        dir.path(),
        "reader",
        &["list", "--run", RUN, "--json", "--full"],
    );
    assert_ok(&output);
    let rows = json_lines(&output);
    assert_eq!(rows[0]["value"], value);
}

#[test]
fn check_edits_preflights_overlap_warnings_and_can_fail() {
    let dir = tempfile::tempdir().unwrap();
    assert_ok(&context(
        dir.path(),
        "worker-a",
        &["own", "--run", RUN, "--glob", "crates/engine/**"],
    ));
    let output = context(
        dir.path(),
        "worker-b",
        &[
            "check-edits",
            "--run",
            RUN,
            "--file",
            "crates/engine/src/context.rs",
        ],
    );
    assert_ok(&output);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("worker-a"), "{stdout}");
    assert!(stdout.contains("crates/engine/**"), "{stdout}");
    assert!(stdout.contains("crates/engine/src/context.rs"), "{stdout}");

    let json = context(
        dir.path(),
        "worker-b",
        &[
            "check-edits",
            "--run",
            RUN,
            "--file",
            "crates/engine/src/context.rs",
            "--json",
        ],
    );
    assert_ok(&json);
    let rows = json_lines(&json);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["worker"], test_worker_id("worker-a"));
    assert_eq!(rows[0]["label"], "worker-a");

    let failing = context(
        dir.path(),
        "worker-b",
        &[
            "check-edits",
            "--run",
            RUN,
            "--file",
            "crates/engine/src/context.rs",
            "--fail",
        ],
    );
    assert_eq!(failing.status.code(), Some(1));

    let outside = context(
        dir.path(),
        "worker-b",
        &[
            "check-edits",
            "--run",
            RUN,
            "--file",
            "crates/core/src/lib.rs",
            "--fail",
        ],
    );
    assert_ok(&outside);
}

#[test]
fn check_edits_relativizes_absolute_files_with_worktree_root() {
    let dir = tempfile::tempdir().unwrap();
    assert_ok(&context(
        dir.path(),
        "worker-a",
        &["own", "--run", RUN, "--glob", "crates/engine/**"],
    ));
    let worktree = dir.path().join("sibling-worktree");
    std::fs::create_dir_all(&worktree).unwrap();
    let changed = worktree.join("crates/engine/src/context.rs");
    let changed = changed.to_str().unwrap();
    let worktree = worktree.to_str().unwrap();
    let output = context(
        dir.path(),
        "worker-b",
        &[
            "check-edits",
            "--run",
            RUN,
            "--file",
            changed,
            "--worktree",
            worktree,
        ],
    );
    assert_ok(&output);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("worker-a"), "{stdout}");
    assert!(stdout.contains("crates/engine/**"), "{stdout}");
}

#[test]
fn entry_json_get_streams_large_escaped_values() {
    let dir = tempfile::tempdir().unwrap();
    let value = format!("{}\r\n\t\"\\{}", "x".repeat(35_000), "y".repeat(35_000));
    assert_ok(&context(
        dir.path(),
        "worker-a",
        &["set", "large", &value, "--run", RUN],
    ));
    let output = context(
        dir.path(),
        "reader",
        &["get", "large", "--run", RUN, "--json"],
    );
    assert_ok(&output);
    let rows = json_lines(&output);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["value"], value);

    let list = context(
        dir.path(),
        "reader",
        &["list", "--run", RUN, "--json", "--full"],
    );
    assert_ok(&list);
    let rows = json_lines(&list);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["value"], value);
}

#[test]
fn brief_json_streams_large_escaped_values() {
    let dir = tempfile::tempdir().unwrap();
    let goal = format!("{}\\\"\n\x1b[31m{}", "g".repeat(35_000), "h".repeat(35_000));
    let constraint = format!("{}\\\"{}", "c".repeat(35_000), "d".repeat(35_000));
    assert_ok(&context(
        dir.path(),
        "lead",
        &[
            "brief",
            "--run",
            RUN,
            "--set",
            goal.as_str(),
            "--constraint",
            constraint.as_str(),
            "--verify",
            "cargo test",
        ],
    ));

    let output = context(dir.path(), "reader", &["brief", "--run", RUN, "--json"]);
    assert_ok(&output);
    let rows = json_lines(&output);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["goal"], goal);
    assert_eq!(rows[0]["constraints"], serde_json::json!([constraint]));
    assert_eq!(
        rows[0]["verification_commands"],
        serde_json::json!(["cargo test"])
    );
}

#[test]
fn handoff_json_list_streams_large_escaped_summaries() {
    let dir = tempfile::tempdir().unwrap();
    let summary = format!("{}\\\"\n\x1b[31m{}", "x".repeat(35_000), "y".repeat(35_000));
    assert_ok(&context(
        dir.path(),
        "worker-a",
        &[
            "handoff",
            "--run",
            RUN,
            "--summary",
            summary.as_str(),
            "--files",
            "src/lib.rs",
            "--branch",
            "main",
            "--question",
            "done?",
        ],
    ));

    let output = context(
        dir.path(),
        "reader",
        &["handoffs", "--run", RUN, "--json", "--full"],
    );
    assert_ok(&output);
    let rows = json_lines(&output);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["summary"], summary);
    assert_eq!(rows[0]["changed_files"], serde_json::json!(["src/lib.rs"]));
    assert_eq!(rows[0]["branch"], "main");
    assert_eq!(rows[0]["open_questions"], serde_json::json!(["done?"]));
}

#[test]
fn handoffs_warn_when_changed_files_overlap_other_ownership() {
    let dir = tempfile::tempdir().unwrap();
    assert_ok(&context(
        dir.path(),
        "worker-a",
        &["own", "--run", RUN, "--glob", "crates/engine/**"],
    ));
    let output = context(
        dir.path(),
        "worker-b",
        &[
            "handoff",
            "--run",
            RUN,
            "--summary",
            "edited engine context",
            "--files",
            "crates/engine/src/context.rs",
        ],
    );
    assert_ok(&output);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("warning:"), "{stderr}");
    assert!(stderr.contains("crates/engine/src/context.rs"), "{stderr}");
    assert!(stderr.contains("crates/engine/**"), "{stderr}");
    assert!(stderr.contains("worker-a"), "{stderr}");

    let absolute = std::env::current_dir()
        .unwrap()
        .join("crates/engine/src/context.rs");
    let absolute = absolute.to_str().unwrap().to_owned();
    let absolute_output = context(
        dir.path(),
        "worker-d",
        &[
            "handoff",
            "--run",
            RUN,
            "--summary",
            "absolute overlap",
            "--files",
            absolute.as_str(),
        ],
    );
    assert_ok(&absolute_output);
    let stderr = String::from_utf8(absolute_output.stderr).unwrap();
    assert!(stderr.contains("warning:"), "{stderr}");

    let json = context(
        dir.path(),
        "worker-c",
        &[
            "handoff",
            "--run",
            RUN,
            "--summary",
            "json overlap",
            "--files",
            "crates/engine/src/context.rs",
            "--json",
        ],
    );
    assert_ok(&json);
    let rows = json_lines(&json);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["overlaps"][0]["worker"], test_worker_id("worker-a"));
    assert_eq!(rows[0]["overlaps"][0]["label"], "worker-a");
}

#[test]
fn handoffs_list_bounded_previews_or_stream_full_payloads() {
    let dir = tempfile::tempdir().unwrap();
    let summary = format!("start{}tail", "x".repeat(300));
    assert_ok(&context(
        dir.path(),
        "worker-a",
        &[
            "handoff",
            "--run",
            RUN,
            "--summary",
            &summary,
            "--files",
            "crates/engine/src/context.rs",
            "--question",
            "open question",
        ],
    ));

    let output = context(dir.path(), "reader", &["handoffs", "--run", RUN, "--json"]);
    assert_ok(&output);
    let rows = json_lines(&output);
    assert_eq!(rows.len(), 1);
    assert!(rows[0]["summary_preview"].as_str().unwrap().len() <= 160);
    assert!(
        !rows[0]["summary_preview"]
            .as_str()
            .unwrap()
            .ends_with("tail")
    );
    assert!(rows[0].get("changed_files").is_none());
    assert_eq!(rows[0]["worker"], test_worker_id("worker-a"));
    assert_eq!(rows[0]["label"], "worker-a");

    let output = context(
        dir.path(),
        "reader",
        &["handoffs", "--run", RUN, "--json", "--full"],
    );
    assert_ok(&output);
    let rows = json_lines(&output);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["summary"], summary);
    assert_eq!(rows[0]["changed_files"][0], "crates/engine/src/context.rs");
    assert_eq!(rows[0]["open_questions"][0], "open question");
    assert_eq!(rows[0]["worker"], test_worker_id("worker-a"));
}

#[test]
fn watch_once_drains_all_update_pages() {
    let dir = tempfile::tempdir().unwrap();
    let scope = hl_core::ContextScope::Run(RUN.parse().unwrap());
    let mut store = hl_engine::context::ContextStore::open(&dir.path().join("data")).unwrap();
    for index in 0..101 {
        store
            .set_entry(scope, &format!("key-{index}"), "value", None)
            .unwrap();
    }
    drop(store);

    let output = context(
        dir.path(),
        "reader",
        &["watch", "--run", RUN, "--after", "0", "--once", "--json"],
    );
    assert_ok(&output);
    assert_eq!(json_lines(&output).len(), 101);
}

#[test]
fn human_readable_get_replaces_terminal_controls() {
    let dir = tempfile::tempdir().unwrap();
    assert_ok(&context(
        dir.path(),
        "worker-a",
        &["set", "control", "before\u{1b}[2Jafter", "--run", RUN],
    ));
    let output = context(dir.path(), "reader", &["get", "control", "--run", RUN]);
    assert_ok(&output);
    assert!(!output.stdout.contains(&0x1b));
    assert_eq!(output.stdout, "before�[2Jafter\n".as_bytes());
}

#[test]
fn human_readable_get_preserves_crlf_line_endings() {
    let dir = tempfile::tempdir().unwrap();
    assert_ok(&context(
        dir.path(),
        "worker-a",
        &["set", "crlf", "before\r\nafter", "--run", RUN],
    ));
    let output = context(dir.path(), "reader", &["get", "crlf", "--run", RUN]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"before\r\nafter\n");
}

#[test]
fn preamble_replaces_terminal_controls_from_handoffs() {
    let dir = tempfile::tempdir().unwrap();
    assert_ok(&context(
        dir.path(),
        "worker-a",
        &["handoff", "--run", RUN, "--summary", "before\u{1b}[2Jafter"],
    ));
    let output = context(
        dir.path(),
        "reader",
        &["preamble", "--run", RUN, "--max-bytes", "4096"],
    );
    assert_ok(&output);
    assert!(!output.stdout.contains(&0x1b));
}

#[test]
fn sanitized_preamble_remains_within_max_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let summary = format!("\u{1b}{}", "x".repeat(500));
    assert_ok(&context(
        dir.path(),
        "worker-a",
        &["handoff", "--run", RUN, "--summary", &summary],
    ));
    let output = context(
        dir.path(),
        "reader",
        &["preamble", "--run", RUN, "--max-bytes", "250"],
    );
    assert_ok(&output);
    assert!(output.stdout.len() <= 250, "len: {}", output.stdout.len());
    assert!(!output.stdout.contains(&0x1b));
}

#[test]
fn worker_authored_writes_require_a_canonical_worker_id() {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .arg("context")
        .args(["set", "key", "value", "--run", RUN])
        .env_remove("HYPERLATTICE_WORKER_ID")
        .env_remove("HYPERLATTICE_WORKER_LABEL")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("pass --worker-id"), "{stderr}");
}

#[test]
fn explicit_worker_id_overrides_invalid_environment_value() {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .arg("context")
        .args([
            "set",
            "key",
            "value",
            "--run",
            RUN,
            "--worker-id",
            "00000000-0000-0000-0000-000000000001",
        ])
        .env("HYPERLATTICE_WORKER_ID", "not-a-uuid")
        .output()
        .unwrap();
    assert_ok(&output);
}

#[test]
fn context_rejects_blank_explicit_worker_labels() {
    let dir = tempfile::tempdir().unwrap();
    let output = context(
        dir.path(),
        "real-worker",
        &["set", "key", "value", "--run", RUN, "--worker", ""],
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("worker label cannot be empty"), "{stderr}");
}

#[test]
fn context_rejects_missing_run_and_invalid_keys() {
    let dir = tempfile::tempdir().unwrap();
    let output = context(dir.path(), "worker", &["get", "missing"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("pass --run or set HYPERLATTICE_RUN_ID"),
        "{stderr}"
    );

    let output = context(
        dir.path(),
        "worker",
        &["set", "bad\nkey", "value", "--run", RUN],
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("context key cannot contain control characters"),
        "{stderr}"
    );
}

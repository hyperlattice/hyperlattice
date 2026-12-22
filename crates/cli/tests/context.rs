use serde_json::Value;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};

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

fn context_with_stdin(dir: &Path, worker: &str, args: &[&str], input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--config-dir")
        .arg(dir.join("config"))
        .arg("--data-dir")
        .arg(dir.join("data"))
        .arg("context")
        .args(args)
        .env("HYPERLATTICE_WORKER_LABEL", worker)
        .env("HYPERLATTICE_WORKER_ID", test_worker_id(worker))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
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

    let output = context(
        dir.path(),
        "reader",
        &["get", "contract", "--run", RUN, "--metadata", "--json"],
    );
    assert_ok(&output);
    let rows = json_lines(&output);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["key"], "contract");
    assert_eq!(rows[0]["version"], 1);
    assert!(rows[0].get("value").is_none());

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
    assert!(rows.iter().all(|row| row.get("value").is_none()));

    let output = context(
        dir.path(),
        "reader",
        &["list", "--run", RUN, "--json", "--values"],
    );
    assert_ok(&output);
    let rows = json_lines(&output);
    assert_eq!(rows[0]["value"], "sqlite-backed");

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

    let output = context(dir.path(), "reader", &["stats", "--run", RUN, "--json"]);
    assert_ok(&output);
    let stats = json_lines(&output);
    assert_eq!(stats.len(), 1);
    assert_eq!(stats[0]["entries"], 2);
    assert_eq!(stats[0]["handoffs"], 1);
    assert_eq!(stats[0]["ownership"], 0);
    assert_eq!(stats[0]["latest_sequence"], 4);
    assert_eq!(stats[0]["has_brief"], true);
    let output = context(
        dir.path(),
        "reader",
        &[
            "watch", "--run", RUN, "--after", "0", "--once", "--json", "--kind", "entry",
        ],
    );
    assert_ok(&output);
    let events = json_lines(&output);
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|event| event["kind"] == "entry"));
    assert_eq!(events[0]["subject"], "contract");
    assert_eq!(events[1]["subject"], "verification");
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
    let output = context(dir.path(), "reader", &["ownership", "--run", RUN, "--json"]);
    assert_ok(&output);
    let rows = json_lines(&output);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["worker"], test_worker_id("worker-a"));
    assert_eq!(rows[0]["label"], "worker-a");
    assert_eq!(rows[0]["branch"], "worker-\u{1b}[31ma");
    assert_eq!(rows[0]["globs"][0], "crates/engine/**");

    let human = context(dir.path(), "reader", &["ownership", "--run", RUN]);
    assert_ok(&human);
    let stdout = String::from_utf8(human.stdout).unwrap();
    assert!(!stdout.contains('\u{1b}'), "{stdout}");
    assert!(stdout.contains('�'), "{stdout}");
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
fn watch_rejects_update_kinds_the_store_never_emits() {
    let dir = tempfile::tempdir().unwrap();
    let output = context(
        dir.path(),
        "reader",
        &[
            "watch",
            "--run",
            RUN,
            "--after",
            "0",
            "--once",
            "--kind",
            "run-created",
        ],
    );
    assert_ne!(output.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("invalid value 'run-created'"),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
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

#[test]
fn import_streams_ndjson_entries_from_stdin() {
    let dir = tempfile::tempdir().unwrap();
    let input = concat!(
        "{\"key\":\"contract\",\"value\":\"sqlite\",\"ignored\":true}\n",
        "{\"key\":\"verification\",\"value\":\"passing\"}\n"
    );
    let output = context_with_stdin(
        dir.path(),
        "worker-a",
        &["import", "--run", RUN, "--json"],
        input,
    );
    assert_ok(&output);
    let rows = json_lines(&output);
    assert_eq!(rows[0]["imported"], 2);

    let output = context(dir.path(), "reader", &["get", "contract", "--run", RUN]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"sqlite\n");
    let output = context(dir.path(), "reader", &["get", "verification", "--run", RUN]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"passing\n");
}

#[test]
fn import_rejects_malformed_json_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let input = concat!(
        "{\"key\":\"first\",\"value\":\"rolled-back\"}\n",
        "not json\n"
    );
    let output = context_with_stdin(dir.path(), "worker-a", &["import", "--run", RUN], input);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("import line 2"), "{stderr}");

    let output = context(dir.path(), "reader", &["list", "--run", RUN]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"");
}

#[test]
fn import_reads_round_tripped_list_output_file() {
    let dir = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    assert_ok(&context(
        source.path(),
        "worker-a",
        &["set", "contract", "sqlite", "--run", RUN],
    ));
    let exported = context(
        source.path(),
        "reader",
        &["list", "--run", RUN, "--json", "--values"],
    );
    assert_ok(&exported);
    let file = dir.path().join("entries.ndjson");
    std::fs::write(&file, &exported.stdout).unwrap();

    let file_arg = file.to_string_lossy().into_owned();
    let output = context(
        dir.path(),
        "worker-b",
        &["import", "--run", RUN, "--file", &file_arg],
    );
    assert_ok(&output);
    let output = context(dir.path(), "reader", &["get", "contract", "--run", RUN]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"sqlite\n");
}

#[test]
fn import_rejects_positional_array_entries() {
    let dir = tempfile::tempdir().unwrap();
    let output = context_with_stdin(
        dir.path(),
        "worker-a",
        &["import", "--run", RUN],
        "[\"contract\",\"wrong-shape\"]\n",
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("invalid context entry JSON"), "{stderr}");
    let output = context(dir.path(), "reader", &["list", "--run", RUN]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"");
}

#[test]
fn paused_import_input_does_not_hold_the_context_write_lock() {
    let dir = tempfile::tempdir().unwrap();
    let mut import = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .arg("context")
        .args(["import", "--run", RUN])
        .env("HYPERLATTICE_WORKER_LABEL", "importer")
        .env("HYPERLATTICE_WORKER_ID", test_worker_id("importer"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    import
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"{\"key\":\"imported\",\"value\":\"done\"}\n")
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(100));

    assert_ok(&context(
        dir.path(),
        "writer",
        &["set", "other", "write", "--run", RUN],
    ));
    drop(import.stdin.take());
    let output = import.wait_with_output().unwrap();
    assert_ok(&output);
    let output = context(dir.path(), "reader", &["get", "imported", "--run", RUN]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"done\n");
}

#[test]
fn import_rejects_duplicate_entry_fields() {
    let dir = tempfile::tempdir().unwrap();
    let output = context_with_stdin(
        dir.path(),
        "worker-a",
        &["import", "--run", RUN],
        "{\"key\":\"contract\",\"key\":\"other\",\"value\":\"ambiguous\"}\n",
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("duplicate field"), "{stderr}");
    let output = context(dir.path(), "reader", &["list", "--run", RUN]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"");
}

#[test]
fn list_can_filter_multiple_key_prefixes() {
    let dir = tempfile::tempdir().unwrap();
    for key in ["alpha-one", "beta", "alpha-two", "gamma"] {
        assert_ok(&context(
            dir.path(),
            "worker-a",
            &["set", key, "value", "--run", RUN],
        ));
    }

    let output = context(
        dir.path(),
        "reader",
        &[
            "list", "--run", RUN, "--json", "--prefix", "alpha-o", "--prefix", "beta",
        ],
    );
    assert_ok(&output);
    let rows = json_lines(&output);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["key"], "alpha-one");
    assert_eq!(rows[1]["key"], "beta");

    let output = context(
        dir.path(),
        "reader",
        &[
            "list",
            "--run",
            RUN,
            "--json",
            "--prefix",
            "alpha-o",
            "--prefix",
            "beta",
            "--after",
            "alpha-one",
        ],
    );
    assert_ok(&output);
    let rows = json_lines(&output);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["key"], "beta");
}

#[test]
fn list_can_combine_exact_keys_and_prefixes() {
    let dir = tempfile::tempdir().unwrap();
    for key in ["alpha-one", "beta", "gamma", "gamma-extra"] {
        assert_ok(&context(
            dir.path(),
            "worker-a",
            &["set", key, "value", "--run", RUN],
        ));
    }

    let output = context(
        dir.path(),
        "reader",
        &[
            "list", "--run", RUN, "--json", "--key", "gamma", "--prefix", "alpha",
        ],
    );
    assert_ok(&output);
    let rows = json_lines(&output);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["key"], "alpha-one");
    assert_eq!(rows[1]["key"], "gamma");

    let output = context(
        dir.path(),
        "reader",
        &["list", "--run", RUN, "--json", "--key", "gamma"],
    );
    assert_ok(&output);
    let rows = json_lines(&output);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["key"], "gamma");
}

#[test]
fn list_can_page_full_values_by_exact_keys_and_prefixes() {
    let dir = tempfile::tempdir().unwrap();
    for key in ["alpha-one", "beta", "gamma", "gamma-extra"] {
        assert_ok(&context(
            dir.path(),
            "worker-a",
            &["set", key, &format!("value-{key}"), "--run", RUN],
        ));
    }

    let output = context(
        dir.path(),
        "reader",
        &[
            "list", "--run", RUN, "--json", "--values", "--key", "gamma", "--prefix", "alpha",
        ],
    );
    assert_ok(&output);
    let rows = json_lines(&output);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["key"], "alpha-one");
    assert_eq!(rows[0]["value"], "value-alpha-one");
    assert_eq!(rows[1]["key"], "gamma");
    assert_eq!(rows[1]["value"], "value-gamma");
}

#[test]
fn list_can_count_exact_keys_and_prefixes() {
    let dir = tempfile::tempdir().unwrap();
    for key in ["alpha-one", "beta", "gamma", "gamma-extra"] {
        assert_ok(&context(
            dir.path(),
            "worker-a",
            &["set", key, "value", "--run", RUN],
        ));
    }

    let output = context(
        dir.path(),
        "reader",
        &[
            "list", "--run", RUN, "--json", "--key", "gamma", "--prefix", "alpha", "--count",
        ],
    );
    assert_ok(&output);
    let rows = json_lines(&output);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["count"], 2);

    let output = context(dir.path(), "reader", &["list", "--run", RUN, "--count"]);
    assert_ok(&output);
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "4");
}

#[test]
fn watch_can_coalesce_repeated_subjects() {
    let dir = tempfile::tempdir().unwrap();
    for (key, value) in [("alpha", "first"), ("alpha", "second"), ("beta", "value")] {
        assert_ok(&context(
            dir.path(),
            "worker-a",
            &["set", key, value, "--run", RUN],
        ));
    }

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch",
            "--run",
            RUN,
            "--after",
            "0",
            "--once",
            "--json",
            "--coalesce",
        ],
    );
    assert_ok(&output);
    let events = json_lines(&output);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["subject"], "alpha");
    assert_eq!(events[1]["subject"], "beta");
    assert!(events[0]["sequence"].as_u64().unwrap() < events[1]["sequence"].as_u64().unwrap());

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch",
            "--run",
            RUN,
            "--after",
            "2",
            "--once",
            "--json",
            "--coalesce",
        ],
    );
    assert_ok(&output);
    let events = json_lines(&output);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["subject"], "beta");
}

#[test]
fn watch_can_filter_one_entry_key() {
    let dir = tempfile::tempdir().unwrap();
    for (key, value) in [("alpha", "first"), ("beta", "value"), ("alpha", "second")] {
        assert_ok(&context(
            dir.path(),
            "worker-a",
            &["set", key, value, "--run", RUN],
        ));
    }

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch", "--run", RUN, "--after", "0", "--once", "--json", "--key", "alpha",
        ],
    );
    assert_ok(&output);
    let events = json_lines(&output);
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|event| event["subject"] == "alpha"));

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch",
            "--run",
            RUN,
            "--after",
            "0",
            "--once",
            "--json",
            "--key",
            "alpha",
            "--coalesce",
        ],
    );
    assert_ok(&output);
    let events = json_lines(&output);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["sequence"], 3);

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch", "--run", RUN, "--after", "0", "--once", "--key", "alpha", "--kind", "brief",
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--key can only be combined with --kind entry"),
        "{stderr}"
    );
}

#[test]
fn watch_can_filter_entry_key_prefixes() {
    let dir = tempfile::tempdir().unwrap();
    for (key, value) in [
        ("alpha", "first"),
        ("beta", "value"),
        ("alpha", "second"),
        ("alphabet", "value"),
    ] {
        assert_ok(&context(
            dir.path(),
            "worker-a",
            &["set", key, value, "--run", RUN],
        ));
    }

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch",
            "--run",
            RUN,
            "--after",
            "0",
            "--once",
            "--json",
            "--key-prefix",
            "alpha",
        ],
    );
    assert_ok(&output);
    let events = json_lines(&output);
    assert_eq!(events.len(), 3);
    assert!(
        events
            .iter()
            .all(|event| event["subject"].as_str().unwrap().starts_with("alpha"))
    );

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch",
            "--run",
            RUN,
            "--after",
            "0",
            "--once",
            "--json",
            "--key-prefix",
            "alpha",
            "--coalesce",
        ],
    );
    assert_ok(&output);
    let events = json_lines(&output);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["subject"], "alpha");
    assert_eq!(events[1]["subject"], "alphabet");
}

#[test]
fn watch_can_filter_worker_handoffs() {
    let dir = tempfile::tempdir().unwrap();
    for (worker, summary) in [
        ("worker-a", "first a"),
        ("worker-b", "first b"),
        ("worker-a", "second a"),
    ] {
        assert_ok(&context(
            dir.path(),
            worker,
            &["handoff", "--run", RUN, "--summary", summary],
        ));
    }
    let worker_a = test_worker_id("worker-a");

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch", "--run", RUN, "--after", "0", "--once", "--json", "--kind", "handoff",
            "--worker", &worker_a,
        ],
    );
    assert_ok(&output);
    let events = json_lines(&output);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["sequence"], 1);
    assert_eq!(events[1]["sequence"], 3);
    assert!(events.iter().all(|event| event["worker"] == worker_a));

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch",
            "--run",
            RUN,
            "--after",
            "0",
            "--once",
            "--json",
            "--kind",
            "handoff",
            "--worker",
            &worker_a,
            "--coalesce",
        ],
    );
    assert_ok(&output);
    let events = json_lines(&output);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["sequence"], 3);

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch", "--run", RUN, "--after", "0", "--once", "--worker", &worker_a,
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--worker requires --kind handoff or --kind ownership"),
        "{stderr}"
    );
}

#[test]
fn watch_can_filter_multiple_entry_keys() {
    let dir = tempfile::tempdir().unwrap();
    for (key, value) in [
        ("alpha", "first"),
        ("beta", "skip"),
        ("gamma", "first"),
        ("alpha", "second"),
        ("gamma", "second"),
    ] {
        assert_ok(&context(
            dir.path(),
            "worker-a",
            &["set", key, value, "--run", RUN],
        ));
    }

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch", "--run", RUN, "--after", "0", "--once", "--json", "--key", "alpha", "--key",
            "gamma",
        ],
    );
    assert_ok(&output);
    let events = json_lines(&output);
    assert_eq!(events.len(), 4);
    assert_eq!(events[0]["sequence"], 1);
    assert_eq!(events[1]["sequence"], 3);
    assert_eq!(events[2]["sequence"], 4);
    assert_eq!(events[3]["sequence"], 5);
    assert!(
        events
            .iter()
            .all(|event| { event["subject"] == "alpha" || event["subject"] == "gamma" })
    );

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch",
            "--run",
            RUN,
            "--after",
            "0",
            "--once",
            "--json",
            "--key",
            "alpha",
            "--key",
            "gamma",
            "--coalesce",
        ],
    );
    assert_ok(&output);
    let events = json_lines(&output);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["sequence"], 4);
    assert_eq!(events[1]["sequence"], 5);
}

#[test]
fn watch_can_filter_multiple_update_kinds() {
    let dir = tempfile::tempdir().unwrap();
    assert_ok(&context(
        dir.path(),
        "lead",
        &["brief", "--run", RUN, "--set", "goal"],
    ));
    assert_ok(&context(
        dir.path(),
        "worker-a",
        &["set", "contract", "value", "--run", RUN],
    ));
    assert_ok(&context(
        dir.path(),
        "worker-a",
        &["handoff", "--run", RUN, "--summary", "done"],
    ));

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch", "--run", RUN, "--after", "0", "--once", "--json", "--kind", "entry", "--kind",
            "handoff",
        ],
    );
    assert_ok(&output);
    let events = json_lines(&output);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["sequence"], 2);
    assert_eq!(events[0]["kind"], "entry");
    assert_eq!(events[1]["sequence"], 3);
    assert_eq!(events[1]["kind"], "handoff");

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch",
            "--run",
            RUN,
            "--after",
            "0",
            "--once",
            "--json",
            "--kind",
            "entry",
            "--kind",
            "handoff",
            "--coalesce",
        ],
    );
    assert_ok(&output);
    let events = json_lines(&output);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["sequence"], 2);
    assert_eq!(events[1]["sequence"], 3);
}

#[test]
fn watch_can_filter_multiple_worker_handoffs() {
    let dir = tempfile::tempdir().unwrap();
    for worker in ["worker-a", "worker-b", "worker-c", "worker-a", "worker-b"] {
        assert_ok(&context(
            dir.path(),
            worker,
            &["handoff", "--run", RUN, "--summary", "update"],
        ));
    }
    let worker_a = test_worker_id("worker-a");
    let worker_b = test_worker_id("worker-b");

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch", "--run", RUN, "--after", "0", "--once", "--json", "--kind", "handoff",
            "--worker", &worker_a, "--worker", &worker_b,
        ],
    );
    assert_ok(&output);
    let events = json_lines(&output);
    assert_eq!(events.len(), 4);
    assert_eq!(events[0]["sequence"], 1);
    assert_eq!(events[1]["sequence"], 2);
    assert_eq!(events[2]["sequence"], 4);
    assert_eq!(events[3]["sequence"], 5);
    assert!(
        events
            .iter()
            .all(|event| { event["worker"] == worker_a || event["worker"] == worker_b })
    );

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch",
            "--run",
            RUN,
            "--after",
            "0",
            "--once",
            "--json",
            "--kind",
            "handoff",
            "--worker",
            &worker_a,
            "--worker",
            &worker_b,
            "--coalesce",
        ],
    );
    assert_ok(&output);
    let events = json_lines(&output);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["sequence"], 4);
    assert_eq!(events[1]["sequence"], 5);
}

#[test]
fn watch_can_filter_multiple_entry_key_prefixes() {
    let dir = tempfile::tempdir().unwrap();
    for (key, value) in [
        ("alpha-one", "first"),
        ("beta", "skip"),
        ("alpha-two", "first"),
        ("alpha-one", "second"),
        ("alpha-two", "second"),
    ] {
        assert_ok(&context(
            dir.path(),
            "worker-a",
            &["set", key, value, "--run", RUN],
        ));
    }

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch",
            "--run",
            RUN,
            "--after",
            "0",
            "--once",
            "--json",
            "--key-prefix",
            "alpha-o",
            "--key-prefix",
            "alpha-t",
        ],
    );
    assert_ok(&output);
    let events = json_lines(&output);
    assert_eq!(events.len(), 4);
    assert_eq!(events[0]["sequence"], 1);
    assert_eq!(events[1]["sequence"], 3);
    assert_eq!(events[2]["sequence"], 4);
    assert_eq!(events[3]["sequence"], 5);

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch",
            "--run",
            RUN,
            "--after",
            "0",
            "--once",
            "--json",
            "--key-prefix",
            "alpha-o",
            "--key-prefix",
            "alpha-t",
            "--coalesce",
        ],
    );
    assert_ok(&output);
    let events = json_lines(&output);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["sequence"], 4);
    assert_eq!(events[1]["sequence"], 5);
}

#[test]
fn watch_can_filter_workers_across_handoff_and_ownership() {
    use hl_core::{
        ContextScope, HandoffRecord, OrchestrationRunId, OwnershipRecord, VerificationStatus,
        WorkerLabel,
    };
    use hl_engine::context::ContextStore;

    let dir = tempfile::tempdir().unwrap();
    let scope = ContextScope::Run(OrchestrationRunId::from_u128(0x42));
    {
        let mut store = ContextStore::open(&dir.path().join("data")).unwrap();
        for worker in ["worker-a", "worker-b", "worker-c"] {
            let worker_id = test_worker_id(worker).parse().unwrap();
            let label = WorkerLabel::new(worker);
            store
                .set_ownership(
                    scope,
                    &OwnershipRecord {
                        worker: worker_id,
                        label: label.clone(),
                        worktree: Path::new("/tmp/worktree").to_path_buf(),
                        branch: None,
                        globs: vec![],
                    },
                )
                .unwrap();
            store
                .record_handoff(
                    scope,
                    &HandoffRecord {
                        worker: worker_id,
                        summary: "update".into(),
                        changed_files: vec![],
                        branch: None,
                        verification_status: VerificationStatus::Ok,
                        open_questions: vec![],
                        updated_at: chrono::Utc::now(),
                    },
                    &label,
                )
                .unwrap();
        }
    }
    let worker_a = test_worker_id("worker-a");
    let worker_b = test_worker_id("worker-b");

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch",
            "--run",
            RUN,
            "--after",
            "0",
            "--once",
            "--json",
            "--kind",
            "handoff",
            "--kind",
            "ownership",
            "--worker",
            &worker_a,
            "--worker",
            &worker_b,
        ],
    );
    assert_ok(&output);
    let events = json_lines(&output);
    assert_eq!(events.len(), 4);
    assert_eq!(events[0]["sequence"], 1);
    assert_eq!(events[1]["sequence"], 2);
    assert_eq!(events[2]["sequence"], 3);
    assert_eq!(events[3]["sequence"], 4);
    assert!(
        events
            .iter()
            .all(|event| { event["worker"] == worker_a || event["worker"] == worker_b })
    );
    assert!(events.iter().any(|event| event["kind"] == "handoff"));
    assert!(events.iter().any(|event| event["kind"] == "ownership"));

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch",
            "--run",
            RUN,
            "--after",
            "0",
            "--once",
            "--json",
            "--kind",
            "handoff",
            "--kind",
            "ownership",
            "--worker",
            &worker_a,
            "--worker",
            &worker_b,
            "--coalesce",
        ],
    );
    assert_ok(&output);
    let events = json_lines(&output);
    assert_eq!(events.len(), 4);
}

#[test]
fn watch_can_combine_entry_keys_and_prefixes() {
    let dir = tempfile::tempdir().unwrap();
    for (key, value) in [
        ("manual", "first"),
        ("beta", "skip"),
        ("alpha-one", "first"),
        ("alpha-two", "first"),
        ("manual", "second"),
        ("alpha-one", "second"),
    ] {
        assert_ok(&context(
            dir.path(),
            "worker-a",
            &["set", key, value, "--run", RUN],
        ));
    }

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch",
            "--run",
            RUN,
            "--after",
            "0",
            "--once",
            "--json",
            "--key",
            "manual",
            "--key-prefix",
            "alpha",
        ],
    );
    assert_ok(&output);
    let events = json_lines(&output);
    assert_eq!(events.len(), 5);
    assert_eq!(events[0]["sequence"], 1);
    assert_eq!(events[1]["sequence"], 3);
    assert_eq!(events[2]["sequence"], 4);
    assert_eq!(events[3]["sequence"], 5);
    assert_eq!(events[4]["sequence"], 6);

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch",
            "--run",
            RUN,
            "--after",
            "0",
            "--once",
            "--json",
            "--key",
            "manual",
            "--key-prefix",
            "alpha",
            "--coalesce",
        ],
    );
    assert_ok(&output);
    let events = json_lines(&output);
    assert_eq!(events.len(), 3);
    assert_eq!(events[0]["sequence"], 4);
    assert_eq!(events[1]["sequence"], 5);
    assert_eq!(events[2]["sequence"], 6);
}

#[test]
fn watch_can_count_filtered_updates() {
    let dir = tempfile::tempdir().unwrap();
    for (key, value) in [
        ("alpha", "first"),
        ("beta", "skip"),
        ("alpha", "second"),
        ("alpha-two", "value"),
    ] {
        assert_ok(&context(
            dir.path(),
            "worker-a",
            &["set", key, value, "--run", RUN],
        ));
    }

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch",
            "--run",
            RUN,
            "--after",
            "0",
            "--json",
            "--key",
            "alpha",
            "--key-prefix",
            "alpha-t",
            "--count",
        ],
    );
    assert_ok(&output);
    let rows = json_lines(&output);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["count"], 3);

    let output = context(
        dir.path(),
        "reader",
        &[
            "watch",
            "--run",
            RUN,
            "--after",
            "0",
            "--json",
            "--key",
            "alpha",
            "--key-prefix",
            "alpha-t",
            "--coalesce",
            "--count",
        ],
    );
    assert_ok(&output);
    let rows = json_lines(&output);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["count"], 2);
}

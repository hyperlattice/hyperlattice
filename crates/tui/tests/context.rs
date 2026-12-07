use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output};

fn context(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--config-dir")
        .arg(dir.join("config"))
        .arg("--data-dir")
        .arg(dir.join("data"))
        .arg("context")
        .args(args)
        .output()
        .unwrap()
}

fn init_run(dir: &Path) -> String {
    let output = context(
        dir,
        &[
            "init",
            "--name",
            "blackboard-test",
            "--goal",
            "ship shared context",
        ],
    );
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    stdout.trim().to_owned()
}

#[test]
fn context_brief_entries_handoffs_and_watch_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let run = init_run(dir.path());

    let output = context(
        dir.path(),
        &[
            "brief",
            "--run",
            &run,
            "--set",
            "coordinate workers",
            "--constraints",
            "stay bounded",
            "--verify",
            "cargo test --workspace",
        ],
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        "coordinate workers"
    );

    let output = context(
        dir.path(),
        &[
            "set",
            "contract",
            "use pull-based context",
            "--run",
            &run,
            "--worker",
            "worker-a",
        ],
    );
    assert_eq!(output.status.code(), Some(0));

    let output = context(dir.path(), &["get", "contract", "--run", &run]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        "use pull-based context"
    );

    let output = context(dir.path(), &["list", "--run", &run, "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["key"], "contract");
    assert_eq!(rows[0]["version"], 1);
    assert_eq!(rows[0]["author_worker"], "worker-a");
    assert!(rows[0].get("value").is_none());
    assert_eq!(rows[0]["value_preview"], "use pull-based context");

    let output = context(
        dir.path(),
        &["list", "--run", &run, "--prefix", "contr", "--json"],
    );
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1);
    let output = context(
        dir.path(),
        &["list", "--run", &run, "--prefix", "other", "--json"],
    );
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stdout.is_empty());

    let output = context(
        dir.path(),
        &["list", "--run", &run, "--limit", "1", "--json"],
    );
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1);
    let output = context(
        dir.path(),
        &[
            "list", "--run", &run, "--after", "contract", "--limit", "1", "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stdout.is_empty());

    let output = context(
        dir.path(),
        &[
            "handoff",
            "--run",
            &run,
            "--worker",
            "worker-a",
            "--summary",
            "store implemented",
            "--file",
            "crates/engine/src/context.rs",
            "--status",
            "ok",
        ],
    );
    assert_eq!(output.status.code(), Some(0));

    let output = context(
        dir.path(),
        &["watch", "--run", &run, "--all", "--timeout", "0", "--json"],
    );
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 4, "{stdout}");
    assert_eq!(rows[0]["kind"], "run_created");
    assert_eq!(rows[1]["kind"], "brief");
    assert_eq!(rows[2]["kind"], "entry");
    assert_eq!(rows[3]["kind"], "handoff");
}

#[test]
fn preamble_is_bounded_and_worker_specific() {
    let dir = tempfile::tempdir().unwrap();
    let run = init_run(dir.path());
    let long_value = "x".repeat(4096);
    let output = context(
        dir.path(),
        &[
            "set",
            "large",
            &long_value,
            "--run",
            &run,
            "--worker",
            "worker-a",
        ],
    );
    assert_eq!(output.status.code(), Some(0));

    let output = context(
        dir.path(),
        &[
            "preamble",
            "--run",
            &run,
            "--worker",
            "worker-a",
            "--max-bytes",
            "512",
        ],
    );
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.trim().len() <= 512, "{}", stdout.len());
    assert!(stdout.contains("Shared orchestration context"));
}

#[test]
fn context_requires_a_run_selector_and_validates_missing_keys() {
    let dir = tempfile::tempdir().unwrap();
    let output = context(dir.path(), &["get", "missing"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("pass --run or set HYPERLATTICE_RUN_ID"),
        "{stderr}"
    );

    let run = init_run(dir.path());
    let output = context(dir.path(), &["get", "missing", "--run", &run]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("no context key missing"), "{stderr}");
}

#[test]
fn handoff_text_output_replaces_terminal_controls() {
    let dir = tempfile::tempdir().unwrap();
    let run = init_run(dir.path());
    let output = context(
        dir.path(),
        &[
            "handoff",
            "--run",
            &run,
            "--worker",
            "worker-a",
            "--summary",
            "done",
            "--file",
            "safe.rs\u{1b}[2Jspoofed.rs",
            "--question",
            "line one\nline two",
        ],
    );
    assert_eq!(output.status.code(), Some(0));

    let output = context(
        dir.path(),
        &["handoff", "--run", &run, "--worker", "worker-a"],
    );
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(!stdout.contains('\u{1b}'), "{stdout:?}");
    assert!(stdout.contains('�'), "{stdout:?}");
}

#[test]
fn watch_all_keeps_watching_until_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let run = init_run(dir.path());
    let started = std::time::Instant::now();
    let output = context(
        dir.path(),
        &["watch", "--run", &run, "--all", "--timeout", "1", "--json"],
    );
    assert_eq!(output.status.code(), Some(0));
    assert!(started.elapsed() >= std::time::Duration::from_secs(1));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("run_created"), "{stdout}");
}

#[test]
fn one_shot_watch_replays_more_than_one_event_batch() {
    let dir = tempfile::tempdir().unwrap();
    let run = init_run(dir.path());
    for index in 0..260 {
        let key = format!("key-{index}");
        let output = context(dir.path(), &["set", &key, "value", "--run", &run]);
        assert_eq!(output.status.code(), Some(0));
    }
    let output = context(
        dir.path(),
        &["watch", "--run", &run, "--all", "--timeout", "0", "--json"],
    );
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 261, "{}", stdout.lines().count());
}

#[test]
fn handoff_write_options_without_summary_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let run = init_run(dir.path());
    let output = context(
        dir.path(),
        &[
            "handoff", "--run", &run, "--worker", "worker-a", "--status", "blocked",
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("require --summary"), "{stderr}");
}

#[test]
fn ownership_round_trips_and_appears_in_preamble() {
    let dir = tempfile::tempdir().unwrap();
    let run = init_run(dir.path());
    let long_glob = format!("crates/{}", "x".repeat(180));
    let output = context(
        dir.path(),
        &[
            "ownership",
            "--run",
            &run,
            "--worker",
            "worker-a",
            "--glob",
            "crates/engine/**",
            "--glob",
            "crates/tui/**",
            "--glob",
            &long_glob,
            "--worktree",
            "/tmp/worker-a",
            "--branch",
            "worker-a-branch",
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0));

    let output = context(
        dir.path(),
        &["ownership", "--run", &run, "--worker", "worker-a", "--json"],
    );
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let ownership: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(ownership["globs"][0], "crates/engine/**");
    assert_eq!(ownership["branch"], "worker-a-branch");

    let output = context(
        dir.path(),
        &[
            "ownership",
            "--run",
            &run,
            "--worker",
            "worker-a",
            "--branch",
            "renamed-branch",
        ],
    );
    assert_eq!(output.status.code(), Some(0));
    let output = context(
        dir.path(),
        &["ownership", "--run", &run, "--worker", "worker-a", "--json"],
    );
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let ownership: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(ownership["globs"][0], "crates/engine/**");
    assert_eq!(ownership["worktree_path"], "/tmp/worker-a");
    assert_eq!(ownership["branch"], "renamed-branch");
    assert_eq!(ownership["globs"][2], long_glob);

    let output = context(dir.path(), &["ownership", "--run", &run, "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let ownership: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(ownership["globs_preview"].as_array().unwrap().len(), 3);
    assert!(!stdout.contains(&long_glob));

    let output = context(
        dir.path(),
        &[
            "ownership",
            "--run",
            &run,
            "--all",
            "--limit",
            "1",
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1);
    let output = context(
        dir.path(),
        &[
            "ownership",
            "--run",
            &run,
            "--all",
            "--after",
            "worker-a",
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stdout.is_empty());

    let output = context(
        dir.path(),
        &["preamble", "--run", &run, "--worker", "worker-a"],
    );
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("crates/engine/**"), "{stdout}");
    assert!(stdout.contains("renamed-branch"), "{stdout}");
}

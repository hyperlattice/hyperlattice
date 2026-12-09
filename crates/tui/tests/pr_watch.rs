#[cfg(unix)]
mod unix_tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    fn write_mock_gh(dir: &Path, responses: &[&str]) -> PathBuf {
        let counter = dir.join("gh_count");
        std::fs::write(&counter, "0").unwrap();
        for (index, body) in responses.iter().enumerate() {
            std::fs::write(dir.join(format!("resp_{index}.json")), body).unwrap();
        }
        let script = dir.join("mock-gh");
        let content = format!(
            r#"#!/bin/sh
COUNT_FILE="{}"
DIR="{}"
MAX={}
if [ "$1 $2" = "pr checks" ]; then
  if [ -f "$DIR/required.json" ]; then
    cat "$DIR/required.json"
    exit 0
  fi
  echo "required checks unavailable in mock" >&2
  exit 1
fi
if [ "$1" = "api" ]; then
  if [ -f "$DIR/inline.json" ]; then
    cat "$DIR/inline.json"
    exit 0
  fi
  echo "inline comments unavailable in mock" >&2
  exit 1
fi
COUNT=$(cat "$COUNT_FILE")
NEXT=$((COUNT + 1))
echo "$NEXT" > "$COUNT_FILE"
if [ "$COUNT" -ge "$MAX" ]; then
  COUNT=$((MAX - 1))
fi
FILE="$DIR/resp_${{COUNT}}.json"
if [ ! -f "$FILE" ]; then
  echo "missing response" >&2
  exit 1
fi
FIRST=$(head -n 1 "$FILE")
if [ "$FIRST" = "ERROR" ]; then
  tail -n +2 "$FILE" >&2
  exit 1
fi
cat "$FILE"
"#,
            counter.display(),
            dir.display(),
            responses.len()
        );
        std::fs::write(&script, content).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    fn pr_json(
        state: &str,
        head_sha: &str,
        checks: &str,
        comments: &str,
        mergeable: &str,
        merge_state: &str,
    ) -> String {
        format!(
            r#"{{"number":17,"url":"https://github.com/org/repo/pull/17","title":"Watch PR","state":"{state}","mergeable":"{mergeable}","mergeStateStatus":"{merge_state}","headRefOid":"{head_sha}","statusCheckRollup":{checks},"reviews":[],"comments":{comments}}}"#
        )
    }

    fn parse_pr_watch_lines(stdout: &str) -> Vec<serde_json::Value> {
        stdout
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|value| value.get("type").and_then(|v| v.as_str()) == Some("pr_watch"))
            .collect()
    }

    #[test]
    fn pr_watch_cli_wakes_on_failed_check_dedupes_and_stops_on_merge() {
        let dir = tempfile::tempdir().unwrap();
        let r0 = pr_json(
            "OPEN",
            "sha1",
            r#"[{"name":"ci","status":"IN_PROGRESS","conclusion":null,"isRequired":true}]"#,
            "[]",
            "MERGEABLE",
            "CLEAN",
        );
        let r1 = pr_json(
            "OPEN",
            "sha1",
            r#"[{"name":"ci","status":"COMPLETED","conclusion":"FAILURE","isRequired":true}]"#,
            "[]",
            "MERGEABLE",
            "UNSTABLE",
        );
        let r2 = r1.clone();
        let r3 = pr_json("MERGED", "sha1", "[]", "[]", "UNKNOWN", "UNKNOWN");
        let gh = write_mock_gh(dir.path(), &[&r0, &r1, &r2, &r3]);

        let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
            .arg("--engine")
            .arg("fake")
            .arg("--config-dir")
            .arg(dir.path().join("config"))
            .arg("--data-dir")
            .arg(dir.path().join("data"))
            .arg("pr-watch")
            .arg("--every")
            .arg("20ms")
            .arg("--cwd")
            .arg(dir.path())
            .arg("--json")
            .env("HYPERLATTICE_GH_BIN", &gh)
            .output()
            .unwrap();

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "stderr={stderr}\nstdout={stdout}");

        let events = parse_pr_watch_lines(&stdout);
        let statuses: Vec<&str> = events
            .iter()
            .filter_map(|e| e.get("status").and_then(|v| v.as_str()))
            .collect();
        assert_eq!(statuses, vec!["watching", "wakeup", "wakeup", "stopped"]);
        assert_eq!(
            events[3].get("stop_reason").and_then(|v| v.as_str()),
            Some("merged")
        );

        let result_runs = stdout
            .lines()
            .filter(|line| line.contains("\"type\":\"result\""))
            .count();
        assert_eq!(
            result_runs, 3,
            "expected the failed-check wakeup to retry after the fake agent failure: {stdout}"
        );
        assert!(dir.path().join("data").join("pr-watch.json").is_file());
    }

    #[test]
    fn pr_watch_cli_persisted_state_dedupes_across_once_invocations() {
        let dir = tempfile::tempdir().unwrap();
        let r0 = pr_json("OPEN", "sha1", "[]", "[]", "MERGEABLE", "CLEAN");
        let r1 = pr_json(
            "OPEN",
            "sha1",
            "[]",
            r#"[{"id":"c1","author":{"login":"reviewer"},"body":"please add a test"}]"#,
            "MERGEABLE",
            "CLEAN",
        );
        let r2 = r1.clone();
        let gh = write_mock_gh(dir.path(), &[&r0, &r1, &r2]);

        let mut statuses = Vec::new();
        for _ in 0..3 {
            let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
                .arg("--engine")
                .arg("fake")
                .arg("--config-dir")
                .arg(dir.path().join("config"))
                .arg("--data-dir")
                .arg(dir.path().join("data"))
                .arg("pr-watch")
                .arg("--once")
                .arg("--no-agent")
                .arg("--cwd")
                .arg(dir.path())
                .arg("--json")
                .env("HYPERLATTICE_GH_BIN", &gh)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "stderr={}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8_lossy(&output.stdout);
            let events = parse_pr_watch_lines(&stdout);
            assert_eq!(events.len(), 1, "{stdout}");
            statuses.push(
                events[0]
                    .get("status")
                    .and_then(|v| v.as_str())
                    .unwrap()
                    .to_owned(),
            );
        }
        assert_eq!(statuses, vec!["watching", "wakeup", "unchanged"]);
    }

    #[test]
    fn pr_watch_cli_caps_comment_only_wakeups_and_stops_on_close() {
        let dir = tempfile::tempdir().unwrap();
        let r0 = pr_json("OPEN", "sha1", "[]", "[]", "MERGEABLE", "CLEAN");
        let r1 = pr_json(
            "OPEN",
            "sha1",
            "[]",
            r#"[{"id":"c1","author":{"login":"a"},"body":"nit 1"}]"#,
            "MERGEABLE",
            "CLEAN",
        );
        let r2 = pr_json(
            "OPEN",
            "sha1",
            "[]",
            r#"[{"id":"c1","author":{"login":"a"},"body":"nit 1"},{"id":"c2","author":{"login":"b"},"body":"nit 2"}]"#,
            "MERGEABLE",
            "CLEAN",
        );
        let r3 = pr_json(
            "OPEN",
            "sha1",
            "[]",
            r#"[{"id":"c1","author":{"login":"a"},"body":"nit 1"},{"id":"c2","author":{"login":"b"},"body":"nit 2"},{"id":"c3","author":{"login":"c"},"body":"nit 3"}]"#,
            "MERGEABLE",
            "CLEAN",
        );
        let r4 = pr_json("CLOSED", "sha1", "[]", "[]", "UNKNOWN", "UNKNOWN");
        let gh = write_mock_gh(dir.path(), &[&r0, &r1, &r2, &r3, &r4]);

        let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
            .arg("--engine")
            .arg("fake")
            .arg("--config-dir")
            .arg(dir.path().join("config"))
            .arg("--data-dir")
            .arg(dir.path().join("data"))
            .arg("pr-watch")
            .arg("--every")
            .arg("20ms")
            .arg("--max-comment-wakeups")
            .arg("2")
            .arg("--no-agent")
            .arg("--cwd")
            .arg(dir.path())
            .arg("--json")
            .env("HYPERLATTICE_GH_BIN", &gh)
            .output()
            .unwrap();

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "stderr={stderr}\nstdout={stdout}");
        let events = parse_pr_watch_lines(&stdout);
        let statuses: Vec<&str> = events
            .iter()
            .filter_map(|e| e.get("status").and_then(|v| v.as_str()))
            .collect();
        assert_eq!(
            statuses,
            vec!["watching", "wakeup", "wakeup", "suppressed", "stopped"]
        );
        assert_eq!(
            events[4].get("stop_reason").and_then(|v| v.as_str()),
            Some("closed")
        );
    }

    #[test]
    fn pr_watch_cli_stops_after_repeated_read_errors() {
        let dir = tempfile::tempdir().unwrap();
        let gh = write_mock_gh(
            dir.path(),
            &["ERROR\nnetwork unavailable", "ERROR\nnetwork unavailable"],
        );

        let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
            .arg("--engine")
            .arg("fake")
            .arg("--config-dir")
            .arg(dir.path().join("config"))
            .arg("--data-dir")
            .arg(dir.path().join("data"))
            .arg("pr-watch")
            .arg("--every")
            .arg("20ms")
            .arg("--max-errors")
            .arg("2")
            .arg("--no-agent")
            .arg("--cwd")
            .arg(dir.path())
            .arg("--json")
            .env("HYPERLATTICE_GH_BIN", &gh)
            .output()
            .unwrap();

        assert!(!output.status.success());
        let stdout = String::from_utf8_lossy(&output.stdout);
        let events = parse_pr_watch_lines(&stdout);
        let statuses: Vec<&str> = events
            .iter()
            .filter_map(|e| e.get("status").and_then(|v| v.as_str()))
            .collect();
        assert_eq!(statuses, vec!["error", "stopped"]);
        assert_eq!(
            events[1].get("stop_reason").and_then(|v| v.as_str()),
            Some("repeated_errors")
        );
    }

    #[test]
    fn pr_watch_cli_uses_required_check_and_inline_comment_enrichment() {
        let dir = tempfile::tempdir().unwrap();
        let r0 = pr_json(
            "OPEN",
            "sha1",
            r#"[
                {"name":"test","workflowName":"CI","status":"IN_PROGRESS","conclusion":null},
                {"name":"lint","workflowName":"CI","status":"IN_PROGRESS","conclusion":null}
            ]"#,
            "[]",
            "MERGEABLE",
            "CLEAN",
        );
        let r1 = pr_json(
            "OPEN",
            "sha1",
            r#"[
                {"name":"test","workflowName":"CI","status":"COMPLETED","conclusion":"SUCCESS"},
                {"name":"lint","workflowName":"CI","status":"IN_PROGRESS","conclusion":null}
            ]"#,
            "[]",
            "MERGEABLE",
            "CLEAN",
        );
        let gh = write_mock_gh(dir.path(), &[&r0, &r1]);
        std::fs::write(
            dir.path().join("required.json"),
            r#"[{"name":"test","workflow":"CI","state":"SUCCESS","bucket":"pass"}]"#,
        )
        .unwrap();
        std::fs::write(dir.path().join("inline.json"), "[]").unwrap();

        let invoke = || {
            Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
                .arg("--engine")
                .arg("fake")
                .arg("--config-dir")
                .arg(dir.path().join("config"))
                .arg("--data-dir")
                .arg(dir.path().join("data"))
                .arg("pr-watch")
                .arg("--once")
                .arg("--no-agent")
                .arg("--cwd")
                .arg(dir.path())
                .arg("--json")
                .env("HYPERLATTICE_GH_BIN", &gh)
                .output()
                .unwrap()
        };
        let first = invoke();
        assert!(
            first.status.success(),
            "stderr={}",
            String::from_utf8_lossy(&first.stderr)
        );

        std::fs::write(
            dir.path().join("inline.json"),
            r#"[{"id":123,"user":{"login":"reviewer"},"body":"Please fix this line.","path":"src/lib.rs","line":9,"pull_request_review_id":44}]"#,
        )
        .unwrap();
        let second = invoke();
        assert!(
            second.status.success(),
            "stderr={}",
            String::from_utf8_lossy(&second.stderr)
        );
        let stdout = String::from_utf8_lossy(&second.stdout);
        let events = parse_pr_watch_lines(&stdout);
        assert_eq!(events.len(), 1, "{stdout}");
        let kinds = events[0]
            .get("events")
            .and_then(|events| events.as_array())
            .unwrap()
            .iter()
            .filter_map(|event| event.get("kind").and_then(|kind| kind.as_str()))
            .collect::<Vec<_>>();
        assert!(
            kinds.contains(&"required_checks_passed"),
            "missing required pass in {kinds:?}: {stdout}"
        );
        assert!(
            kinds.contains(&"new_review_comments"),
            "missing inline comment in {kinds:?}: {stdout}"
        );
        let comments = events[0]["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|event| {
                event.get("kind").and_then(|kind| kind.as_str()) == Some("new_review_comments")
            })
            .unwrap()["items"]
            .as_array()
            .unwrap();
        assert!(
            comments.iter().any(|item| item
                .get("body")
                .and_then(|body| body.as_str())
                .is_some_and(|body| body.starts_with("src/lib.rs:9: "))),
            "{stdout}"
        );
    }

    #[test]
    fn pr_watch_cli_recovers_corrupt_store_with_reset() {
        let dir = tempfile::tempdir().unwrap();
        let r0 = pr_json("OPEN", "sha1", "[]", "[]", "MERGEABLE", "CLEAN");
        let gh = write_mock_gh(dir.path(), &[&r0]);
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("pr-watch.json"), "not json").unwrap();

        let output = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
            .arg("--engine")
            .arg("fake")
            .arg("--config-dir")
            .arg(dir.path().join("config"))
            .arg("--data-dir")
            .arg(&data)
            .arg("pr-watch")
            .arg("--once")
            .arg("--no-agent")
            .arg("--reset")
            .arg("--cwd")
            .arg(dir.path())
            .arg("--json")
            .env("HYPERLATTICE_GH_BIN", &gh)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(data.join("pr-watch.json").is_file());
        assert!(std::fs::read_dir(&data).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".corrupt.")
        }));
    }

    #[test]
    fn pr_watch_cli_concurrent_watchers_do_not_lose_store_updates() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let mut children = Vec::new();
        for number in 1..=8u32 {
            let mock_dir = dir.path().join(format!("mock-{number}"));
            std::fs::create_dir_all(&mock_dir).unwrap();
            let response = pr_json("OPEN", "sha1", "[]", "[]", "MERGEABLE", "CLEAN")
                .replace("\"number\":17", &format!("\"number\":{number}"))
                .replace(
                    "https://github.com/org/repo/pull/17",
                    &format!("https://github.com/org/repo/pull/{number}"),
                );
            let gh = write_mock_gh(&mock_dir, &[&response]);
            let child = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
                .arg("--engine")
                .arg("fake")
                .arg("--config-dir")
                .arg(dir.path().join("config"))
                .arg("--data-dir")
                .arg(&data)
                .arg("pr-watch")
                .arg("--once")
                .arg("--no-agent")
                .arg("--cwd")
                .arg(dir.path())
                .arg("--json")
                .env("HYPERLATTICE_GH_BIN", gh)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            children.push(child);
        }
        for child in children {
            let output = child.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "stderr={}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let store: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(data.join("pr-watch.json")).unwrap())
                .unwrap();
        assert_eq!(
            store
                .get("watches")
                .and_then(|watches| watches.as_object())
                .map_or(0, |watches| watches.len()),
            8,
            "{store}"
        );
    }
}

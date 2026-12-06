use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output};

fn automation(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .current_dir(dir)
        .arg("--engine")
        .arg("fake")
        .arg("--config-dir")
        .arg(dir.join("config"))
        .arg("--data-dir")
        .arg(dir.join("data"))
        .arg("automation")
        .args(args)
        .output()
        .unwrap()
}

fn json_lines(output: &Output) -> Vec<Value> {
    String::from_utf8(output.stdout.clone())
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn init_validate_and_list_manage_installed_automations() {
    let dir = tempfile::tempdir().unwrap();
    let init = automation(dir.path(), &["init", "release"]);
    assert_eq!(init.status.code(), Some(0));
    let path = dir.path().join("config/automations/release.toml");
    assert!(path.is_file());

    let duplicate = automation(dir.path(), &["init", "release"]);
    assert_eq!(duplicate.status.code(), Some(1));

    let validate = automation(dir.path(), &["validate", "release"]);
    assert_eq!(validate.status.code(), Some(0));
    assert!(
        String::from_utf8(validate.stdout)
            .unwrap()
            .contains("valid")
    );

    let validate_json = automation(dir.path(), &["validate", "release", "--json"]);
    assert_eq!(validate_json.status.code(), Some(0));
    let row: Value = serde_json::from_slice(&validate_json.stdout).unwrap();
    assert_eq!(row["type"], "automation_validated");
    assert_eq!(row["valid"], true);
    assert_eq!(row["name"], "Example automation");
    assert_eq!(row["steps"], 2);
    assert_eq!(row["scheduled"], false);

    let list = automation(dir.path(), &["list", "--json"]);
    assert_eq!(list.status.code(), Some(0));
    let rows = json_lines(&list);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["name"], "release");
    assert_eq!(rows[0]["path"], path.to_str().unwrap());
}

#[test]
fn run_executes_shell_steps_and_skips_unreachable_failure_steps() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("checks.toml");
    std::fs::write(
        &spec,
        r##"
name = "checks"
[[step]]
name = "pass"
command = "printf shell-ok > output.txt"
[[step]]
name = "cleanup"
command = "test -f output.txt"
when = "failure"
"##,
    )
    .unwrap();
    let run = automation(dir.path(), &["run", spec.to_str().unwrap(), "--json"]);
    assert_eq!(
        run.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("output.txt")).unwrap(),
        "shell-ok"
    );
    let events = json_lines(&run);
    assert_eq!(events[0]["type"], "automation_started");
    let finished: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "step_finished")
        .collect();
    assert_eq!(finished[0]["step"]["name"], "pass");
    assert_eq!(finished[0]["step"]["status"], "success");
    assert_eq!(finished[1]["step"]["status"], "skipped");
    assert_eq!(events.last().unwrap()["type"], "automation_finished");
    assert_eq!(events.last().unwrap()["success"], true);
    let report = events.last().unwrap()["report"].as_str().unwrap();
    let report: Value = serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
    assert_eq!(report["automation"], "checks");
}

#[test]
fn failure_steps_run_after_shell_failures_and_return_failure_status() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("checks.toml");
    std::fs::write(
        &spec,
        r##"
name = "checks"
[[step]]
name = "fail"
command = "echo problem >&2; exit 7"
[[step]]
name = "recover"
command = "printf recovered > recovery.txt"
when = "failure"
[[step]]
name = "never"
command = "exit 1"
"##,
    )
    .unwrap();
    let run = automation(dir.path(), &["run", spec.to_str().unwrap(), "--json"]);
    assert_eq!(run.status.code(), Some(1));
    assert!(dir.path().join("recovery.txt").is_file());
    let events = json_lines(&run);
    let finished: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "step_finished")
        .collect();
    assert_eq!(finished[0]["step"]["status"], "failed");
    assert_eq!(finished[0]["step"]["exit_code"], 7);
    assert!(
        finished[0]["step"]["error"]
            .as_str()
            .unwrap()
            .contains("problem")
    );
    assert_eq!(finished[1]["step"]["status"], "success");
    assert_eq!(finished[2]["step"]["status"], "skipped");
    assert_eq!(events.last().unwrap()["success"], false);
}

#[test]
fn agent_steps_use_the_fake_engine_and_return_structured_results() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let spec = dir.path().join("agent.toml");
    std::fs::write(
        &spec,
        format!(
            r##"
name = "agent-flow"
[defaults]
cwd = {:?}
timeout = 30
[[step]]
name = "agent"
prompt = "explain the token refresh"
"##,
            workspace
        ),
    )
    .unwrap();
    let run = automation(dir.path(), &["run", spec.to_str().unwrap(), "--json"]);
    assert_eq!(
        run.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let events = json_lines(&run);
    let finished = events
        .iter()
        .find(|event| event["type"] == "step_finished")
        .unwrap();
    assert_eq!(finished["step"]["kind"], "agent");
    assert_eq!(finished["step"]["status"], "success");
    assert!(
        finished["step"]["session"]
            .as_str()
            .is_some_and(|s| s.len() == 36)
    );
    assert!(!finished["step"]["response"].as_str().unwrap().is_empty());
    assert_eq!(events.last().unwrap()["success"], true);
}

#[test]
fn run_can_start_and_stop_at_named_steps() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("range.toml");
    std::fs::write(
        &spec,
        r##"
name = "range"
[[step]]
name = "one"
command = "printf one > one.txt"
[[step]]
name = "two"
command = "printf two > two.txt"
[[step]]
name = "three"
command = "printf three > three.txt"
[[step]]
name = "four"
command = "printf four > four.txt"
"##,
    )
    .unwrap();
    let run = automation(
        dir.path(),
        &[
            "run",
            spec.to_str().unwrap(),
            "--json",
            "--start-at",
            "two",
            "--until",
            "three",
        ],
    );
    assert_eq!(
        run.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(!dir.path().join("one.txt").exists());
    assert!(dir.path().join("two.txt").is_file());
    assert!(dir.path().join("three.txt").is_file());
    assert!(!dir.path().join("four.txt").exists());
    let events = json_lines(&run);
    let finished: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "step_finished")
        .collect();
    assert_eq!(finished.len(), 2);
    assert_eq!(finished[0]["step"]["name"], "two");
    assert_eq!(finished[1]["step"]["name"], "three");
    let report: Value = serde_json::from_slice(
        &std::fs::read(events.last().unwrap()["report"].as_str().unwrap()).unwrap(),
    )
    .unwrap();
    assert_eq!(report["steps"].as_array().unwrap().len(), 2);

    let missing = automation(
        dir.path(),
        &["run", spec.to_str().unwrap(), "--start-at", "missing"],
    );
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        String::from_utf8(missing.stderr)
            .unwrap()
            .contains("no automation step named missing")
    );
}

#[test]
fn dry_run_prints_the_rendered_plan_without_executing_steps() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("plan.toml");
    std::fs::write(
        &spec,
        r##"
name = "planned"
[defaults]
cwd = "{{workspace}}"
[[step]]
name = "write"
command = "printf '{{target}}' > dry-run-output.txt"
[[step]]
name = "agent"
prompt = "inspect {{target}}"
"##,
    )
    .unwrap();
    let run = automation(
        dir.path(),
        &[
            "run",
            spec.to_str().unwrap(),
            "--dry-run",
            "--var",
            &format!("workspace={}", dir.path().display()),
            "--var",
            "target=release ready",
        ],
    );
    assert_eq!(
        run.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8(run.stdout).unwrap();
    assert!(
        stdout.contains("plan	write	shell	printf 'release ready'"),
        "{stdout}"
    );
    assert!(
        stdout.contains("plan	agent	agent	inspect release ready"),
        "{stdout}"
    );
    assert!(!dir.path().join("dry-run-output.txt").exists());
    assert!(!dir.path().join("data/automation-runs").exists());

    let run = automation(
        dir.path(),
        &[
            "run",
            spec.to_str().unwrap(),
            "--dry-run",
            "--json",
            "--var",
            &format!("workspace={}", dir.path().display()),
            "--var",
            "target=release ready",
        ],
    );
    assert_eq!(
        run.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let events = json_lines(&run);
    assert_eq!(events[0]["type"], "automation_plan");
    assert_eq!(
        events[0]["automation"]["step"][0]["command"],
        "printf 'release ready' > dry-run-output.txt"
    );
}

#[test]
fn run_passes_runtime_environment_variables_to_steps() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("env.toml");
    std::fs::write(
        &spec,
        r##"
name = "env"
[[step]]
name = "write"
command = "printf \"$AUTOMATION_VALUE\" > env-output.txt"
"##,
    )
    .unwrap();
    let run = automation(
        dir.path(),
        &[
            "run",
            spec.to_str().unwrap(),
            "--env",
            "AUTOMATION_VALUE=runtime secret",
        ],
    );
    assert_eq!(
        run.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("env-output.txt")).unwrap(),
        "runtime secret"
    );

    let bad = automation(
        dir.path(),
        &["run", spec.to_str().unwrap(), "--env", "1BAD=value"],
    );
    assert_eq!(bad.status.code(), Some(1));
    let stderr = String::from_utf8(bad.stderr).unwrap();
    assert!(
        stderr.contains("invalid automation environment variable name"),
        "{stderr}"
    );
}

#[test]
fn retries_failed_steps_until_they_succeed() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("retry.toml");
    std::fs::write(
        &spec,
        r##"
name = "retry"
[[step]]
name = "flaky"
command = "if test -f retry-marker; then printf ok > retry-output.txt; else touch retry-marker; exit 7; fi"
retries = 2
"##,
    )
    .unwrap();
    let run = automation(dir.path(), &["run", spec.to_str().unwrap(), "--json"]);
    assert_eq!(
        run.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("retry-output.txt")).unwrap(),
        "ok"
    );
    let events = json_lines(&run);
    let finished = events
        .iter()
        .find(|event| event["type"] == "step_finished")
        .unwrap();
    assert_eq!(finished["step"]["status"], "success");
    assert_eq!(finished["step"]["attempts"], 2);
}

#[test]
fn validation_rejects_conflicting_step_types() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("bad.toml");
    std::fs::write(
        &spec,
        "[[step]]\nname = \"bad\"\ncommand = \"true\"\nprompt = \"hello\"\n",
    )
    .unwrap();
    let validate = automation(dir.path(), &["validate", spec.to_str().unwrap()]);
    assert_eq!(validate.status.code(), Some(1));
    assert!(
        String::from_utf8(validate.stderr)
            .unwrap()
            .contains("cannot contain both")
    );
}

#[test]
fn run_substitutes_variables_before_executing_steps() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("variables.toml");
    std::fs::write(
        &spec,
        r##"
name = "variables"
[defaults]
cwd = "{{workspace}}"
[[step]]
name = "write"
command = "printf '{{target}}' > variable-output.txt"
"##,
    )
    .unwrap();
    let missing = automation(dir.path(), &["run", spec.to_str().unwrap(), "--json"]);
    assert_eq!(missing.status.code(), Some(1));
    let stderr = String::from_utf8(missing.stderr).unwrap();
    assert!(
        stderr.contains("missing automation variable workspace"),
        "{stderr}"
    );
    assert!(!dir.path().join("variable-output.txt").exists());

    let run = automation(
        dir.path(),
        &[
            "run",
            spec.to_str().unwrap(),
            "--json",
            "--var",
            &format!("workspace={}", dir.path().display()),
            "--var",
            "target=release ready",
        ],
    );
    assert_eq!(
        run.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("variable-output.txt")).unwrap(),
        "release ready"
    );
}

#[test]
fn steps_can_use_prior_step_output_variables() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("outputs.toml");
    std::fs::write(
        &spec,
        r##"
name = "outputs"
[[step]]
name = "produce"
command = "printf token"
[[step]]
name = "consume"
command = "test '{{steps.produce.stdout_tail}}' = token && printf consumed > consumed.txt"
[[step]]
name = "fail"
command = "printf broken >&2; exit 3"
[[step]]
name = "recover"
command = "test '{{steps.fail.stderr_tail}}' = broken && test '{{steps.fail.exit_code}}' = 3 && printf recovered > recovered.txt"
when = "failure"
"##,
    )
    .unwrap();
    let run = automation(dir.path(), &["run", spec.to_str().unwrap(), "--json"]);
    assert_eq!(
        run.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("consumed.txt")).unwrap(),
        "consumed"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("recovered.txt")).unwrap(),
        "recovered"
    );

    let plan = automation(
        dir.path(),
        &["run", spec.to_str().unwrap(), "--dry-run", "--json"],
    );
    assert_eq!(plan.status.code(), Some(0));
    let stdout = String::from_utf8(plan.stdout).unwrap();
    assert!(stdout.contains("{{steps.produce.stdout_tail}}"), "{stdout}");

    let reserved = automation(
        dir.path(),
        &[
            "run",
            spec.to_str().unwrap(),
            "--var",
            "steps.produce.stdout_tail=wrong",
        ],
    );
    assert_eq!(reserved.status.code(), Some(1));
    assert!(
        String::from_utf8(reserved.stderr)
            .unwrap()
            .contains("steps. are reserved")
    );
}

#[test]
fn agent_steps_can_continue_a_session_created_by_an_earlier_step() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("stateful.toml");
    let existing = "00000000-0000-0000-0000-000000000c04";
    std::fs::write(
        &spec,
        format!(
            r##"
name = "stateful"
[[step]]
name = "select"
command = "printf {existing}"
[[step]]
name = "continue"
prompt = "continue the investigation"
session = "{{{{steps.select.stdout_tail}}}}"
"##
        ),
    )
    .unwrap();
    let run = automation(dir.path(), &["run", spec.to_str().unwrap(), "--json"]);
    assert_eq!(
        run.status.code(),
        Some(0),
        "stdout: {}
stderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let events = json_lines(&run);
    let steps: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "step_finished")
        .collect();
    assert_eq!(steps.len(), 2, "{events:?}");
    assert_eq!(steps[1]["step"]["session"], existing);
}
#[test]
fn shell_steps_cannot_declare_a_session() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("invalid-session.toml");
    std::fs::write(
        &spec,
        r##"
name = "invalid-session"
[[step]]
name = "shell"
command = "true"
session = "00000000-0000-0000-0000-000000000000"
"##,
    )
    .unwrap();
    let run = automation(dir.path(), &["validate", spec.to_str().unwrap()]);
    assert_eq!(run.status.code(), Some(1));
    assert!(
        String::from_utf8(run.stderr)
            .unwrap()
            .contains("cannot use session with a shell command")
    );
}

#[test]
fn agent_steps_can_load_and_render_prompt_files() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("prompt-file.toml");
    std::fs::create_dir_all(dir.path().join("prompts")).unwrap();
    std::fs::write(
        dir.path().join("prompts/review.txt"),
        "check {{steps.select.stdout_tail}}",
    )
    .unwrap();
    std::fs::write(
        &spec,
        r##"
name = "prompt-file"
[[step]]
name = "select"
command = "printf fail"
[[step]]
name = "review"
prompt_file = "prompts/review.txt"
"##,
    )
    .unwrap();
    let run = automation(dir.path(), &["run", spec.to_str().unwrap(), "--json"]);
    assert_eq!(run.status.code(), Some(1));
    let events = json_lines(&run);
    let review = events
        .iter()
        .find(|event| event["type"] == "step_finished" && event["step"]["name"] == "review")
        .unwrap();
    assert_eq!(review["step"]["kind"], "agent");
    assert_eq!(review["step"]["status"], "failed");

    let conflicting = dir.path().join("conflicting.toml");
    std::fs::write(
        &conflicting,
        r##"
[[step]]
name = "bad"
command = "true"
prompt_file = "prompts/review.txt"
"##,
    )
    .unwrap();
    let validate = automation(dir.path(), &["validate", conflicting.to_str().unwrap()]);
    assert_eq!(validate.status.code(), Some(1));
    assert!(
        String::from_utf8(validate.stderr)
            .unwrap()
            .contains("more than one of command, prompt, or prompt_file")
    );
}

#[test]
fn run_can_write_the_report_to_a_requested_path() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("report.toml");
    let report_path = dir.path().join("artifacts/latest.json");
    std::fs::write(
        &spec,
        r##"
name = "report"
[[step]]
name = "pass"
command = "true"
"##,
    )
    .unwrap();
    let run = automation(
        dir.path(),
        &[
            "run",
            spec.to_str().unwrap(),
            "--json",
            "--report",
            report_path.to_str().unwrap(),
        ],
    );
    assert_eq!(
        run.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let report: Value = serde_json::from_slice(&std::fs::read(&report_path).unwrap()).unwrap();
    assert_eq!(report["automation"], "report");
    assert_eq!(report["success"], true);
    let events = json_lines(&run);
    assert_eq!(
        events.last().unwrap()["report"].as_str().unwrap(),
        report_path.to_str().unwrap()
    );
}

#[test]
fn serve_once_runs_scheduled_automations_and_exits() {
    let dir = tempfile::tempdir().unwrap();
    let installed = dir.path().join("config/automations");
    std::fs::create_dir_all(&installed).unwrap();
    std::fs::write(
        installed.join("scheduled.toml"),
        r##"
name = "scheduled"
every = "10s"
[[step]]
name = "write"
command = "printf ran > scheduled-output.txt"
"##,
    )
    .unwrap();
    std::fs::write(
        installed.join("manual.toml"),
        r##"
name = "manual"
[[step]]
name = "write"
command = "printf manual > manual-output.txt"
"##,
    )
    .unwrap();
    let run = automation(dir.path(), &["serve", "--once"]);
    assert_eq!(
        run.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("config/automations/scheduled-output.txt"))
            .unwrap(),
        "ran"
    );
    assert!(
        !dir.path()
            .join("config/automations/manual-output.txt")
            .exists()
    );
}

#[test]
fn run_loads_environment_variables_from_env_files() {
    let dir = tempfile::tempdir().unwrap();
    let env_file = dir.path().join("workflow.env");
    std::fs::write(
        &env_file,
        "# comment\nTOKEN_VALUE=from-file\nexport SECOND_VALUE=exported\n\n",
    )
    .unwrap();
    let spec = dir.path().join("env-file.toml");
    std::fs::write(
        &spec,
        r##"
name = "env-file"
[[step]]
name = "write"
command = "printf %s \"$TOKEN_VALUE:$SECOND_VALUE\" > env-output.txt"
"##,
    )
    .unwrap();
    let run = automation(
        dir.path(),
        &[
            "run",
            spec.to_str().unwrap(),
            "--env-file",
            env_file.to_str().unwrap(),
        ],
    );
    assert_eq!(
        run.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("env-output.txt")).unwrap(),
        "from-file:exported"
    );

    std::fs::write(&env_file, "not an assignment\n").unwrap();
    let run = automation(
        dir.path(),
        &[
            "run",
            spec.to_str().unwrap(),
            "--env-file",
            env_file.to_str().unwrap(),
        ],
    );
    assert_eq!(run.status.code(), Some(1));
    assert!(
        String::from_utf8(run.stderr)
            .unwrap()
            .contains("invalid environment line 1")
    );
}

#[test]
fn reports_lists_stored_runs_newest_first() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("quick.toml");
    std::fs::write(
        &spec,
        r##"
name = "quick"
[[step]]
name = "pass"
command = "true"
"##,
    )
    .unwrap();
    let run = automation(dir.path(), &["run", spec.to_str().unwrap()]);
    assert_eq!(
        run.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let output = automation(dir.path(), &["reports", "--json", "--limit", "1"]);
    assert_eq!(output.status.code(), Some(0));
    let rows: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["automation"], "quick");
    assert_eq!(rows[0]["success"], true);
    assert_eq!(rows[0]["steps"], 1);
    assert_eq!(rows[0]["failed_steps"], 0);
    assert!(Path::new(rows[0]["path"].as_str().unwrap()).exists());

    let output = automation(dir.path(), &["reports", "--limit", "0"]);
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn serve_max_runs_exits_after_bounded_recurring_runs() {
    let dir = tempfile::tempdir().unwrap();
    let installed = dir.path().join("config/automations");
    std::fs::create_dir_all(&installed).unwrap();
    std::fs::write(
        installed.join("scheduled.toml"),
        r##"
name = "scheduled"
every = "10s"
[[step]]
name = "write"
command = "printf ran > bounded-output.txt"
"##,
    )
    .unwrap();
    let started = std::time::Instant::now();
    let run = automation(dir.path(), &["serve", "--max-runs", "1"]);
    assert_eq!(
        run.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    assert!(
        dir.path()
            .join("config/automations/bounded-output.txt")
            .exists()
    );
}

#[test]
fn step_environment_overrides_run_environment_and_renders_variables() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("step-env.toml");
    std::fs::write(
        &spec,
        r##"
name = "step-env"
[[step]]
name = "write"
command = "printenv STEP_TOKEN > token.txt"
[step.env]
STEP_TOKEN = "{{token}}-inner"
"##,
    )
    .unwrap();
    let run = automation(
        dir.path(),
        &[
            "run",
            spec.to_str().unwrap(),
            "--var",
            "token=outer",
            "--env",
            "STEP_TOKEN=global",
        ],
    );
    assert_eq!(
        run.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("token.txt")).unwrap(),
        "outer-inner\n"
    );
}

#[test]
fn reports_can_filter_to_failed_runs() {
    let dir = tempfile::tempdir().unwrap();
    let reports = dir.path().join("data/automation-runs");
    std::fs::create_dir_all(&reports).unwrap();
    for (name, success) in [
        ("20261206T100000.000Z-ok.json", true),
        ("20261206T100001.000Z-fail.json", false),
    ] {
        std::fs::write(
            reports.join(name),
            format!(
                r#"{{"automation":"nightly","success":{success},"duration_ms":2,"steps":[{{"status":"failed"}}]}}"#
            ),
        )
        .unwrap();
    }
    let output = automation(dir.path(), &["reports", "--failed", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let rows = json_lines(&output);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["success"], false);
    let output = automation(
        dir.path(),
        &["reports", "--automation", "nightly", "--json"],
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(json_lines(&output).len(), 2);
    let output = automation(dir.path(), &["reports", "--automation", "other", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stdout.is_empty());
}

#[test]
fn run_loads_automation_variables_from_var_files() {
    let dir = tempfile::tempdir().unwrap();
    let vars = dir.path().join("vars.env");
    std::fs::write(
        &vars,
        "# config\nworkspace=from-file\nexport channel=stable\n",
    )
    .unwrap();
    let spec = dir.path().join("vars.toml");
    std::fs::write(
        &spec,
        r##"
name = "vars"
[[step]]
name = "write"
command = "printf '{{workspace}}:{{channel}}' > vars-output.txt"
"##,
    )
    .unwrap();
    let run = automation(
        dir.path(),
        &[
            "run",
            spec.to_str().unwrap(),
            "--var-file",
            vars.to_str().unwrap(),
            "--var",
            "workspace=cli-wins",
        ],
    );
    assert_eq!(
        run.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("vars-output.txt")).unwrap(),
        "cli-wins:stable"
    );
}

#[test]
fn serve_skip_initial_waits_before_recurring_runs() {
    let dir = tempfile::tempdir().unwrap();
    let installed = dir.path().join("config/automations");
    std::fs::create_dir_all(&installed).unwrap();
    std::fs::write(
        installed.join("scheduled.toml"),
        r##"
name = "scheduled"
every = "10s"
[[step]]
name = "write"
command = "printf ran > delayed-output.txt"
"##,
    )
    .unwrap();
    let started = std::time::Instant::now();
    let run = automation(dir.path(), &["serve", "--max-runs", "1", "--skip-initial"]);
    assert_eq!(
        run.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(started.elapsed() >= std::time::Duration::from_secs(10));
    assert!(
        dir.path()
            .join("config/automations/delayed-output.txt")
            .exists()
    );
}

#[test]
fn resume_restarts_from_the_first_failed_step_with_prior_outputs() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("resume.toml");
    std::fs::write(
        &spec,
        r##"
name = "resume-flow"
[[step]]
name = "first"
command = "printf first-output"
[[step]]
name = "gate"
command = "test -f fixed"
[[step]]
name = "copy"
command = "printf '{{steps.first.stdout_tail}}' > copied.txt"
"##,
    )
    .unwrap();
    let first = automation(dir.path(), &["run", spec.to_str().unwrap(), "--json"]);
    assert_eq!(first.status.code(), Some(1));
    let events = json_lines(&first);
    let report = events.last().unwrap()["report"]
        .as_str()
        .unwrap()
        .to_owned();

    std::fs::write(dir.path().join("fixed"), "").unwrap();
    let resumed = automation(
        dir.path(),
        &["run", spec.to_str().unwrap(), "--json", "--resume", &report],
    );
    assert_eq!(
        resumed.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("copied.txt")).unwrap(),
        "first-output"
    );
    let events = json_lines(&resumed);
    let final_report = events.last().unwrap()["report"].as_str().unwrap();
    let final_report: Value =
        serde_json::from_slice(&std::fs::read(final_report).unwrap()).unwrap();
    assert_eq!(final_report["success"], true);
    assert_eq!(final_report["steps"].as_array().unwrap().len(), 3);
    assert_eq!(final_report["steps"][0]["name"], "first");
    assert_eq!(final_report["steps"][1]["status"], "success");
}

#[test]
fn prune_reports_removes_old_files_and_supports_dry_run() {
    let dir = tempfile::tempdir().unwrap();
    let reports = dir.path().join("data/automation-runs");
    std::fs::create_dir_all(&reports).unwrap();
    let now = std::time::SystemTime::now();
    for (name, age_days) in [
        ("new.json", 0),
        ("old-one.json", 8),
        ("old-two.json", 9),
        ("old-three.json", 10),
    ] {
        let path = reports.join(name);
        let artifacts = dir.path().join("data/automation-artifacts/old-one-run");
        let contents = if name == "old-one.json" {
            std::fs::create_dir_all(&artifacts).unwrap();
            std::fs::write(artifacts.join("001-step.attempt1.stdout"), "output").unwrap();
            serde_json::json!({"artifacts": artifacts}).to_string()
        } else {
            "{}".to_owned()
        };
        std::fs::write(&path, contents).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(now - std::time::Duration::from_secs(age_days * 24 * 3600))
            .unwrap();
    }
    let dry = automation(
        dir.path(),
        &[
            "prune",
            "--older-than",
            "7d",
            "--keep",
            "1",
            "--dry-run",
            "--json",
        ],
    );
    assert_eq!(dry.status.code(), Some(0));
    let row: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(row["removed"], 3);
    assert!(reports.join("old-one.json").is_file());
    assert!(
        dir.path()
            .join("data/automation-artifacts/old-one-run")
            .is_dir()
    );

    let run = automation(dir.path(), &["prune", "--older-than", "7d", "--keep", "1"]);
    assert_eq!(run.status.code(), Some(0));
    assert!(reports.join("new.json").is_file());
    assert!(!reports.join("old-one.json").exists());
    assert!(!reports.join("old-two.json").exists());
    assert!(!reports.join("old-three.json").exists());
    assert!(
        !dir.path()
            .join("data/automation-artifacts/old-one-run")
            .exists()
    );
}

#[test]
fn retry_delay_waits_between_attempts() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("retry-delay.toml");
    std::fs::write(
        &spec,
        r##"
name = "retry-delay"
[[step]]
name = "flaky"
command = "test -f once || (touch once; exit 1)"
retries = 1
retry_delay = 1
"##,
    )
    .unwrap();
    let started = std::time::Instant::now();
    let run = automation(dir.path(), &["run", spec.to_str().unwrap(), "--json"]);
    assert_eq!(run.status.code(), Some(0));
    assert!(started.elapsed() >= std::time::Duration::from_secs(1));
    let events = json_lines(&run);
    let step = events
        .iter()
        .find(|event| event["type"] == "step_finished")
        .unwrap();
    assert_eq!(step["step"]["status"], "success");
    assert_eq!(step["step"]["attempts"], 2);
}

#[test]
fn adjacent_parallel_steps_run_concurrently() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("parallel.toml");
    std::fs::write(
        &spec,
        r##"
name = "parallel-flow"
[[step]]
name = "one"
command = "sleep 1"
parallel = true
[[step]]
name = "two"
command = "sleep 1"
parallel = true
[[step]]
name = "three"
command = "sleep 1"
parallel = true
"##,
    )
    .unwrap();
    let started = std::time::Instant::now();
    let run = automation(dir.path(), &["run", spec.to_str().unwrap(), "--json"]);
    assert_eq!(run.status.code(), Some(0));
    let elapsed = started.elapsed();
    assert!(elapsed >= std::time::Duration::from_secs(1), "{elapsed:?}");
    assert!(
        elapsed < std::time::Duration::from_millis(2500),
        "{elapsed:?}"
    );
    let events = json_lines(&run);
    let finished: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "step_finished")
        .collect();
    assert_eq!(finished.len(), 3);
    assert!(
        finished
            .iter()
            .all(|event| event["step"]["status"] == "success")
    );
}

#[test]
fn automation_artifacts_capture_full_step_output() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("artifacts.toml");
    std::fs::write(
        &spec,
        r##"
name = "artifacts"
[[step]]
name = "emit"
command = "yes abcdefghijklmnopqrstuvwxyz | head -c 27000; printf 'full stderr' >&2"
"##,
    )
    .unwrap();
    let run = automation(
        dir.path(),
        &["run", spec.to_str().unwrap(), "--json", "--artifacts"],
    );
    assert_eq!(
        run.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let events = json_lines(&run);
    let finished = events
        .iter()
        .find(|event| event["type"] == "automation_finished")
        .unwrap();
    let report_path = finished["report"].as_str().unwrap();
    let report: Value = serde_json::from_slice(&std::fs::read(report_path).unwrap()).unwrap();
    let artifacts = report["artifacts"].as_str().unwrap();
    let artifact_dir = std::path::Path::new(artifacts);
    let stdout = std::fs::read_to_string(artifact_dir.join("001-emit.attempt1.stdout")).unwrap();
    assert_eq!(stdout.len(), 27_000);
    assert!(stdout.ends_with("abcdefghijklmnopqrstuvwxyz\n"));
    let stdout_tail = report["steps"][0]["stdout_tail"].as_str().unwrap();
    assert!(stdout_tail.len() <= 8192, "{}", stdout_tail.len());
    assert!(
        stdout_tail
            .trim_end()
            .ends_with("abcdefghijklmnopqrstuvwxyz")
    );
    assert_eq!(
        std::fs::read_to_string(artifact_dir.join("001-emit.attempt1.stderr")).unwrap(),
        "full stderr"
    );
}

#[test]
fn parallel_limit_serializes_parallel_step_chunks() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("parallel-limit.toml");
    std::fs::write(
        &spec,
        r##"
name = "parallel-limit-flow"
parallel_limit = 1
[[step]]
name = "one"
command = "sleep 1"
parallel = true
[[step]]
name = "two"
command = "sleep 1"
parallel = true
[[step]]
name = "three"
command = "sleep 1"
parallel = true
"##,
    )
    .unwrap();
    let started = std::time::Instant::now();
    let run = automation(dir.path(), &["run", spec.to_str().unwrap(), "--json"]);
    assert_eq!(run.status.code(), Some(0));
    let elapsed = started.elapsed();
    assert!(elapsed >= std::time::Duration::from_secs(3), "{elapsed:?}");
    assert!(
        elapsed < std::time::Duration::from_millis(4500),
        "{elapsed:?}"
    );

    std::fs::write(
        &spec,
        r##"
name = "invalid-parallel-limit"
parallel_limit = 0
[[step]]
name = "one"
command = "true"
parallel = true
"##,
    )
    .unwrap();
    let invalid = automation(dir.path(), &["run", spec.to_str().unwrap(), "--json"]);
    assert_eq!(invalid.status.code(), Some(1));
    assert!(
        String::from_utf8(invalid.stderr)
            .unwrap()
            .contains("parallel_limit")
    );
}

#[test]
fn shell_output_capture_still_reports_bounded_tail() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("large-output.toml");
    std::fs::write(
        &spec,
        r##"
name = "large-output"
[[step]]
name = "emit"
command = "yes abcdefghijklmnopqrstuvwxyz | head -c 27000"
"##,
    )
    .unwrap();
    let run = automation(dir.path(), &["run", spec.to_str().unwrap(), "--json"]);
    assert_eq!(
        run.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let events = json_lines(&run);
    let finished = events
        .iter()
        .find(|event| event["type"] == "step_finished")
        .unwrap();
    let tail = finished["step"]["stdout_tail"].as_str().unwrap();
    assert!(tail.len() <= 8192, "{}", tail.len());
    assert!(tail.ends_with("abcdefghijklmnopqrstuvwxyz"), "{tail}");
}

#[test]
fn output_tail_bytes_configures_report_tail_size() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("large-output.toml");
    std::fs::write(
        &spec,
        r##"
name = "large-output"
output_tail_bytes = 16384
[[step]]
name = "emit"
command = "yes abcdefghijklmnopqrstuvwxyz | head -c 27000"
"##,
    )
    .unwrap();
    let run = automation(dir.path(), &["run", spec.to_str().unwrap(), "--json"]);
    assert_eq!(
        run.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let events = json_lines(&run);
    let finished = events
        .iter()
        .find(|event| event["type"] == "step_finished")
        .unwrap();
    let tail = finished["step"]["stdout_tail"].as_str().unwrap();
    assert!(tail.len() > 8192, "{}", tail.len());
    assert!(tail.len() <= 16384, "{}", tail.len());
    assert!(tail.ends_with("abcdefghijklmnopqrstuvwxyz"), "{tail}");

    std::fs::write(
        &spec,
        r##"
name = "invalid-output-tail"
output_tail_bytes = 0
[[step]]
name = "emit"
command = "true"
"##,
    )
    .unwrap();
    let invalid = automation(dir.path(), &["validate", spec.to_str().unwrap()]);
    assert_eq!(invalid.status.code(), Some(1));
    assert!(
        String::from_utf8(invalid.stderr)
            .unwrap()
            .contains("output_tail_bytes")
    );
}

#[cfg(target_os = "linux")]
#[test]
fn shell_timeout_terminates_process_group_children() {
    let dir = tempfile::tempdir().unwrap();
    let pid_path = dir.path().join("sleeper.pid");
    let command = format!(
        "sleep 30 & printf '%s' \"$!\" > '{}'; wait",
        pid_path.display()
    );
    let escaped = command.replace('\\', "\\\\").replace('"', "\\\"");
    let spec = dir.path().join("process-group.toml");
    std::fs::write(
        &spec,
        format!(
            r#"
name = "process-group"
[[step]]
name = "spawn"
timeout = 1
command = "{escaped}"
"#
        ),
    )
    .unwrap();
    let run = automation(dir.path(), &["run", spec.to_str().unwrap(), "--json"]);
    assert_ne!(run.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&run.stdout).contains("timed out"),
        "{}",
        String::from_utf8_lossy(&run.stdout)
    );
    let pid = std::fs::read_to_string(pid_path).unwrap();
    let proc = std::path::PathBuf::from(format!("/proc/{pid}"));
    for _ in 0..20 {
        if !proc.exists() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!(
        "timed-out shell child process still exists at {}",
        proc.display()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn workflow_timeout_cancels_process_group_children() {
    let dir = tempfile::tempdir().unwrap();
    let pid_path = dir.path().join("workflow-sleeper.pid");
    let command = format!(
        "sleep 30 & printf '%s' \"$!\" > '{}'; wait",
        pid_path.display()
    );
    let escaped = command.replace('\\', "\\\\").replace('"', "\\\"");
    let spec = dir.path().join("workflow-timeout.toml");
    std::fs::write(
        &spec,
        format!(
            r#"
name = "workflow-timeout"
[[step]]
name = "spawn"
command = "{escaped}"
"#
        ),
    )
    .unwrap();
    let run = automation(
        dir.path(),
        &["run", spec.to_str().unwrap(), "--json", "--timeout", "1"],
    );
    assert_eq!(
        run.status.code(),
        Some(124),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(
        String::from_utf8_lossy(&run.stdout).contains("automation_timeout"),
        "{}",
        String::from_utf8_lossy(&run.stdout)
    );
    let pid = std::fs::read_to_string(pid_path).unwrap();
    let proc = std::path::PathBuf::from(format!("/proc/{pid}"));
    for _ in 0..20 {
        if !proc.exists() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!(
        "timed-out workflow child process still exists at {}",
        proc.display()
    );
}

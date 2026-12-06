use std::path::Path;
use std::process::{Command, Output};

fn usage(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("fake")
        .arg("--config-dir")
        .arg(dir.join("config"))
        .arg("--data-dir")
        .arg(dir.join("data"))
        .arg("usage")
        .args(args)
        .output()
        .unwrap()
}

fn rows(output: &Output) -> Vec<serde_json::Value> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn usage_json_reports_every_account_and_its_windows() {
    let dir = tempfile::tempdir().unwrap();
    let output = usage(dir.path(), &["--json"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows = rows(&output);
    assert_eq!(rows.len(), 4);
    assert!(rows.iter().any(|row| {
        row["account"] == "codex-personal"
            && row["provider"] == "codex"
            && row["state"] == "stale"
            && row["windows"][0]["label"] == "5h"
            && row["windows"][0]["used_pct"] == 3.0
    }));
    assert!(rows.iter().any(|row| {
        row["account"] == "devin-team-a"
            && row["provider"] == "devin"
            && row["state"] == "fresh"
            && row["windows"][0]["label"] == "wk"
    }));
}

#[test]
fn usage_account_filter_accepts_provider_names() {
    let dir = tempfile::tempdir().unwrap();
    let output = usage(dir.path(), &["--json", "--account", "codex"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows = rows(&output);
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row["provider"] == "codex"));
    assert!(rows.iter().any(|row| row["account"] == "codex-work"));
    assert!(rows.iter().any(|row| row["account"] == "codex-personal"));
}

#[test]
fn usage_spend_includes_token_totals_when_requested() {
    let dir = tempfile::tempdir().unwrap();
    let output = usage(dir.path(), &["--json", "--spend"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows = rows(&output);
    let work = rows
        .iter()
        .find(|row| row["account"] == "codex-work")
        .unwrap();
    assert_eq!(work["tokens"]["five_hours"], 612_000);
    assert_eq!(work["tokens"]["week"], 38_900_000);
    let personal = rows
        .iter()
        .find(|row| row["account"] == "codex-personal")
        .unwrap();
    assert_eq!(personal["tokens"]["five_hours"], 0);
    assert_eq!(personal["tokens"]["week"], 2_450_000);
    let devin = rows
        .iter()
        .find(|row| row["account"] == "devin-team-a")
        .unwrap();
    assert!(devin["tokens"]["five_hours"].is_null());
}

#[test]
fn usage_human_output_is_tab_separated() {
    let dir = tempfile::tempdir().unwrap();
    let output = usage(dir.path(), &[]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 4);
    assert!(stdout.contains("codex-personal\tcodex\tstale\t5h=3.0%"));
    assert!(stdout.contains("devin-team-a\tdevin\tfresh\twk=35.0%"));
}

#[test]
fn usage_rejects_an_unknown_account() {
    let dir = tempfile::tempdir().unwrap();
    let output = usage(dir.path(), &["--account", "missing"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("no account matches missing"), "{stderr}");
}

#[test]
fn usage_budgets_imply_spend_and_fail_when_exceeded() {
    let dir = tempfile::tempdir().unwrap();
    let output = usage(
        dir.path(),
        &["--json", "--account", "codex-work", "--budget-week", "1000"],
    );
    assert!(!output.status.success());
    let rows = rows(&output);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["tokens"]["week"], 38_900_000);
    assert_eq!(rows[0]["budget"]["week"], 1000);
    assert_eq!(rows[0]["budget"]["over"], true);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("token budget exceeded"), "{stderr}");
}

#[test]
fn usage_budgets_succeed_within_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    let output = usage(
        dir.path(),
        &[
            "--account",
            "codex-work",
            "--budget-five-hours",
            "1000000",
            "--budget-week",
            "40000000",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("tokens_5h=612000"), "{stdout}");
    assert!(stdout.contains("budget=within"), "{stdout}");
}

#[test]
fn usage_budgets_reject_unmeasured_devin_accounts() {
    let dir = tempfile::tempdir().unwrap();
    let output = usage(
        dir.path(),
        &["--account", "devin-team-a", "--budget-week", "1000"],
    );
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("not available for Devin"), "{stderr}");
}

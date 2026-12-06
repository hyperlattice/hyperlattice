use chrono::Utc;
use eyre::{Context as _, Result, bail, eyre};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::process::Command;

const OUTPUT_TAIL_BYTES: usize = 8 * 1024;
const MIN_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Clone, Debug)]
pub struct Runner {
    pub executable: PathBuf,
    pub engine: String,
    pub config: PathBuf,
    pub data: PathBuf,
    pub default_paths: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Automation {
    pub name: Option<String>,
    pub every: Option<String>,
    #[serde(default)]
    pub defaults: StepDefaults,
    #[serde(rename = "step")]
    pub steps: Vec<Step>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct StepDefaults {
    pub cwd: Option<PathBuf>,
    pub account: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission: Option<String>,
    pub timeout: Option<u64>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Step {
    pub name: String,
    pub command: Option<String>,
    pub prompt: Option<String>,
    #[serde(default)]
    pub when: When,
    pub cwd: Option<PathBuf>,
    pub account: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission: Option<String>,
    pub timeout: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum When {
    #[default]
    Success,
    Failure,
    Always,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Success,
    Failed,
    Skipped,
}

#[derive(Clone, Debug, Serialize)]
pub struct StepResult {
    pub name: String,
    pub kind: &'static str,
    pub status: StepStatus,
    pub exit_code: Option<i32>,
    pub duration_ms: u128,
    pub stdout_tail: String,
    pub stderr_tail: String,
    pub response: Option<String>,
    pub session: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RunReport {
    pub automation: String,
    pub path: PathBuf,
    pub success: bool,
    pub duration_ms: u128,
    pub steps: Vec<StepResult>,
}

pub fn automation_path(config: &Path, value: &str) -> Result<PathBuf> {
    let direct = PathBuf::from(value);
    let simple_name = !value.ends_with(".toml") && !value.contains('/') && !value.contains('\\');
    if simple_name {
        let path = config.join("automations").join(format!("{value}.toml"));
        if path.is_file() {
            return path.canonicalize().map_err(Into::into);
        }
    }
    if direct.is_file() {
        return direct.canonicalize().map_err(Into::into);
    }
    if !simple_name {
        bail!("automation file {value} does not exist");
    }
    bail!("no automation named {value}")
}

pub fn load(path: &Path) -> Result<Automation> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("could not read automation {}", path.display()))?;
    let automation: Automation = toml::from_str(&text)
        .with_context(|| format!("could not parse automation {}", path.display()))?;
    validate(&automation)?;
    Ok(automation)
}

pub fn validate(automation: &Automation) -> Result<()> {
    if automation.steps.is_empty() {
        bail!("automation must contain at least one [[step]]");
    }
    if let Some(every) = &automation.every {
        parse_interval(every)?;
    }
    if let Some(permission) = &automation.defaults.permission {
        validate_permission(permission)?;
    }
    let mut names = HashSet::new();
    for step in &automation.steps {
        if step.name.trim().is_empty() {
            bail!("automation step names cannot be empty");
        }
        if !names.insert(step.name.clone()) {
            bail!("duplicate automation step name {}", step.name);
        }
        match (&step.command, &step.prompt) {
            (Some(_), None) | (None, Some(_)) => {}
            (Some(_), Some(_)) => {
                bail!("step {} cannot contain both command and prompt", step.name)
            }
            (None, None) => bail!("step {} needs command or prompt", step.name),
        }
        if let Some(command) = &step.command
            && command.trim().is_empty()
        {
            bail!("step {} has an empty command", step.name);
        }
        if let Some(prompt) = &step.prompt
            && prompt.trim().is_empty()
        {
            bail!("step {} has an empty prompt", step.name);
        }
        if let Some(permission) = &step.permission {
            validate_permission(permission)?;
        }
    }
    Ok(())
}

fn validate_permission(permission: &str) -> Result<()> {
    if matches!(permission, "auto" | "read-only" | "full-access") {
        Ok(())
    } else {
        bail!("permission must be auto, read-only, or full-access")
    }
}

pub fn parse_interval(value: &str) -> Result<Duration> {
    let value = value.trim();
    let split = value
        .find(|c: char| c.is_ascii_alphabetic())
        .unwrap_or(value.len());
    let amount: u64 = value[..split]
        .trim()
        .parse()
        .map_err(|_| eyre!("invalid interval {value}"))?;
    let unit = value[split..].trim();
    let multiplier = match unit {
        "s" | "sec" | "secs" | "second" | "seconds" => 1,
        "m" | "min" | "mins" | "minute" | "minutes" => 60,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
        "d" | "day" | "days" => 24 * 3600,
        _ => bail!("invalid interval unit in {value}"),
    };
    let seconds = amount
        .checked_mul(multiplier)
        .ok_or_else(|| eyre!("interval {value} is too large"))?;
    let duration = Duration::from_secs(seconds);
    if duration < MIN_INTERVAL {
        bail!("automation intervals must be at least 10 seconds");
    }
    Ok(duration)
}

pub fn parse_variable(value: &str) -> Result<(String, String)> {
    let Some((name, text)) = value.split_once('=') else {
        bail!("automation variables use name=value");
    };
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        bail!("invalid automation variable name {name}");
    }
    Ok((name.to_owned(), text.to_owned()))
}

fn render_text(text: &str, variables: &[(String, String)]) -> Result<String> {
    let mut output = String::with_capacity(text.len());
    let mut copied = 0;
    while let Some(relative) = text[copied..].find("{{") {
        let start = copied + relative;
        output.push_str(&text[copied..start]);
        let content_start = start + 2;
        let Some(end) = text[content_start..]
            .find("}}")
            .map(|end| content_start + end)
        else {
            output.push_str(&text[start..]);
            copied = text.len();
            break;
        };
        let name = text[content_start..end].trim();
        let valid = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if valid {
            let Some((_, value)) = variables.iter().find(|(key, _)| key == name) else {
                bail!("missing automation variable {name}");
            };
            output.push_str(value);
        } else {
            output.push_str(&text[start..end + 2]);
        }
        copied = end + 2;
    }
    output.push_str(&text[copied..]);
    Ok(output)
}

fn render_optional(value: &mut Option<String>, variables: &[(String, String)]) -> Result<()> {
    if let Some(text) = value {
        *text = render_text(text, variables)?;
    }
    Ok(())
}

fn render_path(value: &mut Option<PathBuf>, variables: &[(String, String)]) -> Result<()> {
    if let Some(path) = value {
        let rendered = render_text(&path.to_string_lossy(), variables)?;
        *path = PathBuf::from(rendered);
    }
    Ok(())
}

pub fn render_variables(
    automation: &Automation,
    variables: &[(String, String)],
) -> Result<Automation> {
    let mut automation = automation.clone();
    render_path(&mut automation.defaults.cwd, variables)?;
    render_optional(&mut automation.defaults.account, variables)?;
    render_optional(&mut automation.defaults.model, variables)?;
    render_optional(&mut automation.defaults.effort, variables)?;
    render_optional(&mut automation.defaults.permission, variables)?;
    for step in &mut automation.steps {
        render_optional(&mut step.command, variables)?;
        render_optional(&mut step.prompt, variables)?;
        render_path(&mut step.cwd, variables)?;
        render_optional(&mut step.account, variables)?;
        render_optional(&mut step.model, variables)?;
        render_optional(&mut step.effort, variables)?;
        render_optional(&mut step.permission, variables)?;
    }
    validate(&automation)?;
    Ok(automation)
}

fn automation_name(automation: &Automation, path: &Path) -> String {
    automation.name.clone().unwrap_or_else(|| {
        path.file_stem()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "automation".into())
    })
}

fn tail(text: &str) -> String {
    if text.len() <= OUTPUT_TAIL_BYTES {
        return text.to_owned();
    }
    let mut start = text.len() - OUTPUT_TAIL_BYTES;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_owned()
}

fn step_kind(step: &Step) -> &'static str {
    if step.command.is_some() {
        "shell"
    } else {
        "agent"
    }
}

fn merged<'a>(step: &'a Step, defaults: &'a StepDefaults) -> MergedStep<'a> {
    MergedStep {
        cwd: step.cwd.as_ref().or(defaults.cwd.as_ref()),
        account: step.account.as_ref().or(defaults.account.as_ref()),
        model: step.model.as_ref().or(defaults.model.as_ref()),
        effort: step.effort.as_ref().or(defaults.effort.as_ref()),
        permission: step.permission.as_ref().or(defaults.permission.as_ref()),
        timeout: step.timeout.or(defaults.timeout),
    }
}

struct MergedStep<'a> {
    cwd: Option<&'a PathBuf>,
    account: Option<&'a String>,
    model: Option<&'a String>,
    effort: Option<&'a String>,
    permission: Option<&'a String>,
    timeout: Option<u64>,
}

fn step_cwd(step: &Step, merged: &MergedStep, base: &Path) -> Result<PathBuf> {
    let cwd = merged.cwd.cloned().unwrap_or_else(|| PathBuf::from("."));
    let cwd = if cwd.is_absolute() {
        cwd
    } else {
        base.join(cwd)
    };
    let cwd = cwd
        .canonicalize()
        .with_context(|| format!("step {} working folder does not exist", step.name))?;
    if !cwd.is_dir() {
        bail!("step {} working folder is not a folder", step.name);
    }
    Ok(cwd)
}

fn json_event(value: &serde_json::Value) -> Result<()> {
    println!("{}", serde_json::to_string(value)?);
    Ok(())
}

fn human_step_finished(result: &StepResult) {
    let status = match result.status {
        StepStatus::Success => "ok",
        StepStatus::Failed => "fail",
        StepStatus::Skipped => "skip",
    };
    println!(
        "{status}\t{}\t{}ms{}",
        result.name,
        result.duration_ms,
        result
            .error
            .as_deref()
            .map(|error| format!("\t{error}"))
            .unwrap_or_default()
    );
}

async fn command_output(
    mut command: Command,
    timeout_seconds: Option<u64>,
) -> Result<std::process::Output> {
    let output = command.output();
    match timeout_seconds {
        Some(seconds) => match tokio::time::timeout(Duration::from_secs(seconds), output).await {
            Ok(output) => Ok(output?),
            Err(_) => bail!("step timed out after {seconds}s"),
        },
        None => Ok(output.await?),
    }
}

async fn execute_step(
    runner: &Runner,
    step: &Step,
    base: &Path,
    defaults: &StepDefaults,
) -> StepResult {
    let started = Instant::now();
    let kind = step_kind(step);
    let merged = merged(step, defaults);
    let result = async {
        let cwd = step_cwd(step, &merged, base)?;
        let mut command = if let Some(shell_command) = &step.command {
            let (shell, flag) = if cfg!(windows) {
                ("cmd", "/C")
            } else {
                ("sh", "-c")
            };
            let mut command = Command::new(shell);
            command.arg(flag).arg(shell_command);
            command
        } else {
            let prompt = step.prompt.as_deref().unwrap_or_default();
            let mut command = Command::new(&runner.executable);
            command.arg("--engine").arg(&runner.engine);
            if !runner.default_paths {
                command
                    .arg("--config-dir")
                    .arg(&runner.config)
                    .arg("--data-dir")
                    .arg(&runner.data);
            }
            command
                .arg("exec")
                .arg(prompt)
                .arg("--cwd")
                .arg(&cwd)
                .arg("--json");
            if let Some(account) = merged.account {
                command.arg("--account").arg(account);
            }
            if let Some(model) = merged.model {
                command.arg("--model").arg(model);
            }
            if let Some(effort) = merged.effort {
                command.arg("--effort").arg(effort);
            }
            if let Some(permission) = merged.permission {
                command.arg("--permission").arg(permission);
            }
            command
        };
        command.current_dir(&cwd);
        command.kill_on_drop(true);
        let output = command_output(command, merged.timeout).await?;
        Ok::<_, eyre::Report>((output, step.command.is_none()))
    }
    .await;

    match result {
        Ok((output, agent)) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let mut response = None;
            let mut session = None;
            let mut agent_error = None;
            if agent {
                for line in stdout.lines().rev() {
                    let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
                        continue;
                    };
                    if value.get("type").and_then(|kind| kind.as_str()) != Some("result") {
                        continue;
                    }
                    response = value
                        .get("response")
                        .and_then(|text| text.as_str())
                        .map(str::to_owned);
                    session = value
                        .get("session")
                        .and_then(|text| text.as_str())
                        .map(str::to_owned);
                    agent_error = value
                        .get("error")
                        .and_then(|text| text.as_str())
                        .map(str::to_owned);
                    break;
                }
            }
            let error = agent_error.or_else(|| {
                (!output.status.success()).then(|| {
                    let detail = tail(stderr.trim());
                    if detail.is_empty() {
                        format!("command exited with {}", output.status)
                    } else {
                        detail
                    }
                })
            });
            StepResult {
                name: step.name.clone(),
                kind,
                status: if error.is_none() {
                    StepStatus::Success
                } else {
                    StepStatus::Failed
                },
                exit_code: output.status.code(),
                duration_ms: started.elapsed().as_millis(),
                stdout_tail: tail(stdout.trim()),
                stderr_tail: tail(stderr.trim()),
                response,
                session,
                error,
            }
        }
        Err(error) => StepResult {
            name: step.name.clone(),
            kind,
            status: StepStatus::Failed,
            exit_code: None,
            duration_ms: started.elapsed().as_millis(),
            stdout_tail: String::new(),
            stderr_tail: String::new(),
            response: None,
            session: None,
            error: Some(error.to_string()),
        },
    }
}

fn skipped_step(step: &Step) -> StepResult {
    StepResult {
        name: step.name.clone(),
        kind: step_kind(step),
        status: StepStatus::Skipped,
        exit_code: None,
        duration_ms: 0,
        stdout_tail: String::new(),
        stderr_tail: String::new(),
        response: None,
        session: None,
        error: None,
    }
}

fn save_report(data: &Path, report: &RunReport) -> Result<PathBuf> {
    let dir = data.join("automation-runs");
    std::fs::create_dir_all(&dir)?;
    let slug: String = report
        .automation
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let path = dir.join(format!(
        "{}-{slug}-{}.json",
        Utc::now().format("%Y%m%dT%H%M%S%.3fZ"),
        uuid::Uuid::new_v4().simple()
    ));
    let bytes = serde_json::to_vec_pretty(report)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true).mode(0o600);
        std::io::Write::write_all(&mut options.open(&path)?, &bytes)?;
    }
    #[cfg(not(unix))]
    std::fs::write(&path, bytes)?;
    Ok(path)
}

pub async fn run_file(runner: &Runner, path: &Path, json: bool) -> Result<i32> {
    run_file_with_variables(runner, path, json, &[]).await
}

pub async fn run_file_with_variables(
    runner: &Runner,
    path: &Path,
    json: bool,
    variables: &[(String, String)],
) -> Result<i32> {
    let started = Instant::now();
    let automation = render_variables(&load(path)?, variables)?;
    let name = automation_name(&automation, path);
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    if json {
        json_event(&serde_json::json!({
            "type": "automation_started",
            "name": name,
            "path": path,
        }))?;
    } else {
        println!("automation\t{name}");
    }
    let mut failed_before = false;
    let mut results = Vec::new();
    for step in &automation.steps {
        let should_run = match step.when {
            When::Always => true,
            When::Success => !failed_before,
            When::Failure => failed_before,
        };
        if !should_run {
            let result = skipped_step(step);
            if json {
                json_event(&serde_json::json!({
                    "type": "step_finished",
                    "step": result,
                }))?;
            } else {
                human_step_finished(&result);
            }
            results.push(result);
            continue;
        }
        if json {
            json_event(&serde_json::json!({
                "type": "step_started",
                "name": step.name,
                "kind": step_kind(step),
            }))?;
        } else {
            println!("run\t{}", step.name);
        }
        let result = execute_step(runner, step, base, &automation.defaults).await;
        if result.status == StepStatus::Failed {
            failed_before = true;
        }
        if json {
            json_event(&serde_json::json!({
                "type": "step_finished",
                "step": result,
            }))?;
        } else {
            human_step_finished(&result);
        }
        results.push(result);
    }
    let success = results
        .iter()
        .all(|result| result.status != StepStatus::Failed);
    let report = RunReport {
        automation: name,
        path: path.to_owned(),
        success,
        duration_ms: started.elapsed().as_millis(),
        steps: results,
    };
    let report_path = save_report(&runner.data, &report)?;
    if json {
        json_event(&serde_json::json!({
            "type": "automation_finished",
            "success": report.success,
            "duration_ms": report.duration_ms,
            "report": report_path,
        }))?;
    } else {
        println!(
            "{}\t{}ms\t{}",
            if report.success { "ok" } else { "fail" },
            report.duration_ms,
            report_path.display()
        );
    }
    Ok(if report.success { 0 } else { 1 })
}

pub fn list(config: &Path) -> Result<Vec<PathBuf>> {
    let dir = config.join("automations");
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(&dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "toml") {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

pub fn init(config: &Path, name: &str, force: bool) -> Result<PathBuf> {
    if name.trim().is_empty() || name.contains('/') || name.contains('\\') {
        bail!("automation name must be a simple file name");
    }
    let dir = config.join("automations");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{name}.toml"));
    if path.exists() && !force {
        bail!(
            "{} already exists; pass --force to replace it",
            path.display()
        );
    }
    let contents = r#"name = "Example automation"
# every = "1h"  # used by `hyperlattice automation serve`

[defaults]
# account = "codex"
permission = "auto"
timeout = 600

[[step]]
name = "test"
command = "cargo test"

[[step]]
name = "review"
prompt = "Review the current changes for concrete correctness bugs. If there are none, say so."
when = "success"
"#;
    std::fs::write(&path, contents)?;
    Ok(path)
}

pub async fn serve(runner: &Runner, json: bool) -> Result<()> {
    let mut automations = Vec::new();
    for path in list(&runner.config)? {
        let automation = load(&path)?;
        if let Some(every) = &automation.every {
            automations.push((path, parse_interval(every)?));
        }
    }
    if automations.is_empty() {
        bail!("no automations with an every interval are installed");
    }
    if !json {
        println!("serving\t{} automation(s)", automations.len());
    }
    let mut tasks = tokio::task::JoinSet::new();
    for (path, interval) in automations {
        let runner = runner.clone();
        tasks.spawn(async move {
            let mut interval = interval;
            loop {
                let started = Instant::now();
                let current = load(&path)
                    .ok()
                    .and_then(|automation| automation.every)
                    .and_then(|every| parse_interval(&every).ok());
                if let Some(current) = current {
                    interval = current;
                    let _ = run_file(&runner, &path, json).await;
                }
                let elapsed = started.elapsed();
                if elapsed < interval {
                    tokio::time::sleep(interval - elapsed).await;
                }
            }
        });
    }
    if let Some(result) = tasks.join_next().await {
        result?;
    }
    std::future::pending::<()>().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_validates_shell_and_agent_steps() {
        let automation: Automation = toml::from_str(
            r##"
name = "release"
[[step]]
name = "test"
command = "cargo test"
[[step]]
name = "fix"
prompt = "fix failures"
when = "failure"
"##,
        )
        .unwrap();
        validate(&automation).unwrap();
        assert_eq!(automation.steps.len(), 2);
        assert_eq!(automation.steps[1].when, When::Failure);
    }

    #[test]
    fn validation_rejects_duplicates_conflicts_and_bad_permissions() {
        for text in [
            "[[step]]\nname = \"x\"\n",
            "[[step]]\nname = \"x\"\ncommand = \"a\"\nprompt = \"b\"\n",
            "[[step]]\nname = \"x\"\ncommand = \"a\"\npermission = \"everything\"\n",
            "[[step]]\nname = \"x\"\ncommand = \"a\"\n[[step]]\nname = \"x\"\ncommand = \"b\"\n",
        ] {
            let automation: Automation = toml::from_str(text).unwrap();
            assert!(validate(&automation).is_err(), "{text}");
        }
    }

    #[test]
    fn parses_intervals_and_rejects_tiny_or_invalid_values() {
        assert_eq!(parse_interval("30s").unwrap(), Duration::from_secs(30));
        assert_eq!(parse_interval("2h").unwrap(), Duration::from_secs(7200));
        assert!(parse_interval("1s").is_err());
        assert!(parse_interval("forever").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn reports_are_private_and_unique() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let report = RunReport {
            automation: "release".into(),
            path: PathBuf::from("release.toml"),
            success: true,
            duration_ms: 0,
            steps: Vec::new(),
        };
        let first = save_report(dir.path(), &report).unwrap();
        let second = save_report(dir.path(), &report).unwrap();
        assert_ne!(first, second);
        assert_eq!(
            std::fs::metadata(&first).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

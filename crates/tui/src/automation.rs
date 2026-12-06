use chrono::Utc;
use eyre::{Context as _, Result, bail, eyre};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt as _;
use tokio::process::Command;

const OUTPUT_TAIL_BYTES: usize = 8 * 1024;
const MIN_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Clone, Debug)]
pub struct Runner {
    pub executable: PathBuf,
    pub engine: String,
    pub config: PathBuf,
    pub data: PathBuf,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Automation {
    pub name: Option<String>,
    pub every: Option<String>,
    pub parallel_limit: Option<usize>,
    pub output_tail_bytes: Option<usize>,
    #[serde(default)]
    pub defaults: StepDefaults,
    #[serde(rename = "step")]
    pub steps: Vec<Step>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct StepDefaults {
    pub cwd: Option<PathBuf>,
    pub account: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission: Option<String>,
    pub timeout: Option<u64>,
    pub retries: Option<u32>,
    pub retry_delay: Option<u64>,
    pub retry_backoff: Option<bool>,
    pub retry_jitter: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Step {
    pub name: String,
    pub command: Option<String>,
    pub prompt: Option<String>,
    pub prompt_file: Option<String>,
    pub session: Option<String>,
    #[serde(default)]
    pub when: When,
    pub cwd: Option<PathBuf>,
    pub account: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission: Option<String>,
    pub timeout: Option<u64>,
    pub retries: Option<u32>,
    pub retry_delay: Option<u64>,
    pub retry_backoff: Option<bool>,
    pub retry_jitter: Option<bool>,
    #[serde(default)]
    pub parallel: bool,
    pub env: Option<std::collections::BTreeMap<String, String>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum When {
    #[default]
    Success,
    Failure,
    Always,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Success,
    Failed,
    Skipped,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct StepResult {
    pub name: String,
    pub kind: String,
    pub status: StepStatus,
    pub exit_code: Option<i32>,
    pub duration_ms: u128,
    pub attempts: u32,
    pub stdout_tail: String,
    pub stderr_tail: String,
    pub response: Option<String>,
    pub session: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RunReport {
    pub automation: String,
    pub path: PathBuf,
    pub success: bool,
    pub duration_ms: u128,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifacts: Option<PathBuf>,
    pub steps: Vec<StepResult>,
}

#[derive(Clone, Debug, Serialize)]
pub struct StoredReport {
    pub path: PathBuf,
    pub automation: String,
    pub success: bool,
    pub duration_ms: u128,
    pub steps: usize,
    pub failed_steps: usize,
}

#[derive(Deserialize)]
struct StoredStepMetadata {
    status: Option<String>,
}

#[derive(Deserialize)]
struct StoredReportMetadata {
    automation: String,
    success: bool,
    duration_ms: u64,
    steps: Vec<StoredStepMetadata>,
}

#[derive(Deserialize)]
struct StoredReportArtifacts {
    artifacts: Option<PathBuf>,
}

fn stored_report_metadata(path: &Path) -> Option<StoredReportMetadata> {
    let file = std::fs::File::open(path).ok()?;
    serde_json::from_reader(std::io::BufReader::new(file)).ok()
}

fn stored_report_artifacts(path: &Path) -> Option<StoredReportArtifacts> {
    let file = std::fs::File::open(path).ok()?;
    serde_json::from_reader(std::io::BufReader::new(file)).ok()
}

pub fn reports(data: &Path, limit: Option<usize>) -> Result<Vec<StoredReport>> {
    let dir = data.join("automation-runs");
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(&dir)? {
        let path = entry?.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            paths.push(path);
        }
    }
    paths.sort_by_key(|path| std::cmp::Reverse(path.file_name().map(|name| name.to_owned())));
    let mut reports = Vec::new();
    for path in paths {
        let Some(report) = stored_report_metadata(&path) else {
            continue;
        };
        let steps = report.steps.len();
        let failed_steps = report
            .steps
            .iter()
            .filter(|step| step.status.as_deref() == Some("failed"))
            .count();
        reports.push(StoredReport {
            path,
            automation: report.automation,
            success: report.success,
            duration_ms: u128::from(report.duration_ms),
            steps,
            failed_steps,
        });
        if limit.is_some_and(|limit| reports.len() >= limit) {
            break;
        }
    }
    Ok(reports)
}

pub fn prune_reports(
    data: &Path,
    older_than: Duration,
    keep: usize,
    dry_run: bool,
) -> Result<(usize, usize)> {
    let dir = data.join("automation-runs");
    if !dir.is_dir() {
        return Ok((0, 0));
    }
    let mut reports = Vec::new();
    for entry in std::fs::read_dir(&dir)? {
        let path = entry?.path();
        if !path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            continue;
        }
        let Ok(modified) = path.metadata().and_then(|metadata| metadata.modified()) else {
            continue;
        };
        reports.push((modified, path));
    }
    reports.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    let cutoff = std::time::SystemTime::now()
        .checked_sub(older_than)
        .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
    let mut removed = 0usize;
    for (index, (modified, path)) in reports.iter().enumerate() {
        if index < keep || *modified >= cutoff {
            continue;
        }
        removed += 1;
        if !dry_run {
            if let Some(report) = stored_report_artifacts(path)
                && let Some(artifacts) = report.artifacts
                && artifacts.parent() == Some(data.join("automation-artifacts").as_path())
                && artifacts.is_dir()
            {
                std::fs::remove_dir_all(artifacts)?;
            }
            std::fs::remove_file(path)?;
        }
    }
    Ok((removed, reports.len()))
}

pub fn automation_path(config: &Path, value: &str) -> Result<PathBuf> {
    let direct = PathBuf::from(value);
    if direct.is_file() {
        return direct.canonicalize().map_err(Into::into);
    }
    if value.ends_with(".toml") || value.contains('/') || value.contains('\\') {
        bail!("automation file {value} does not exist");
    }
    let path = config.join("automations").join(format!("{value}.toml"));
    if path.is_file() {
        return path.canonicalize().map_err(Into::into);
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
    if automation
        .parallel_limit
        .is_some_and(|limit| !(1..=32).contains(&limit))
    {
        bail!("parallel_limit must be between 1 and 32");
    }
    if automation
        .output_tail_bytes
        .is_some_and(|bytes| !(1..=65_536).contains(&bytes))
    {
        bail!("output_tail_bytes must be between 1 and 65536");
    }
    if let Some(permission) = &automation.defaults.permission {
        validate_permission(permission)?;
    }
    if automation
        .defaults
        .retry_delay
        .is_some_and(|delay| delay > 300)
    {
        bail!("default retry_delay must be at most 300 seconds");
    }
    let mut names = HashSet::new();
    for step in &automation.steps {
        if step.name.trim().is_empty() {
            bail!("automation step names cannot be empty");
        }
        if !names.insert(step.name.clone()) {
            bail!("duplicate automation step name {}", step.name);
        }
        let action_count = usize::from(step.command.is_some())
            + usize::from(step.prompt.is_some())
            + usize::from(step.prompt_file.is_some());
        if step.command.is_some() && step.prompt.is_some() {
            bail!("step {} cannot contain both command and prompt", step.name);
        }
        if action_count > 1 {
            bail!(
                "step {} cannot contain more than one of command, prompt, or prompt_file",
                step.name
            );
        }
        if action_count == 0 {
            bail!("step {} needs command, prompt, or prompt_file", step.name);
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
        if let Some(prompt_file) = &step.prompt_file
            && prompt_file.trim().is_empty()
        {
            bail!("step {} has an empty prompt_file", step.name);
        }
        if step.command.is_some() && step.session.is_some() {
            bail!("step {} cannot use session with a shell command", step.name);
        }
        if let Some(session) = &step.session
            && session.trim().is_empty()
        {
            bail!("step {} has an empty session", step.name);
        }
        if let Some(permission) = &step.permission {
            validate_permission(permission)?;
        }
        if step.retries.is_some_and(|retries| retries > 10) {
            bail!("step {} retries must be at most 10", step.name);
        }
        if step.retry_delay.is_some_and(|delay| delay > 300) {
            bail!("step {} retry_delay must be at most 300 seconds", step.name);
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

pub fn load_env_file(path: &Path) -> Result<Vec<(String, String)>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("could not read environment file {}", path.display()))?;
    let mut env = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let parsed = parse_env(line).map_err(|error| {
            eyre!(
                "invalid environment line {} in {}: {error}",
                index + 1,
                path.display()
            )
        })?;
        env.push(parsed);
    }
    Ok(env)
}

pub fn merge_env(
    file_env: &[(String, String)],
    cli_env: &[(String, String)],
) -> Vec<(String, String)> {
    let mut merged = std::collections::BTreeMap::new();
    for (name, value) in file_env.iter().chain(cli_env) {
        merged.insert(name.clone(), value.clone());
    }
    merged.into_iter().collect()
}

pub fn parse_env(value: &str) -> Result<(String, String)> {
    let Some((name, text)) = value.split_once('=') else {
        bail!("automation environment variables use NAME=value");
    };
    let mut chars = name.chars();
    if !chars
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        || !chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
    {
        bail!("invalid automation environment variable name {name}");
    }
    Ok((name.to_owned(), text.to_owned()))
}

pub fn load_variable_file(path: &Path) -> Result<Vec<(String, String)>> {
    load_env_file(path)?
        .into_iter()
        .map(|(name, value)| parse_variable(&format!("{name}={value}")))
        .collect()
}

pub fn merge_variables(
    file_variables: &[(String, String)],
    cli_variables: &[(String, String)],
) -> Vec<(String, String)> {
    merge_env(file_variables, cli_variables)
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
    if name.starts_with("steps.") {
        bail!("automation variable names starting with steps. are reserved");
    }
    Ok((name.to_owned(), text.to_owned()))
}

fn render_text(text: &str, variables: &[(String, String)]) -> Result<String> {
    render_text_inner(text, variables, false)
}

fn render_text_inner(
    text: &str,
    variables: &[(String, String)],
    allow_step_refs: bool,
) -> Result<String> {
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
                if allow_step_refs && name.starts_with("steps.") {
                    output.push_str(&text[start..end + 2]);
                    copied = end + 2;
                    continue;
                }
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

fn render_optional_deferred(
    value: &mut Option<String>,
    variables: &[(String, String)],
) -> Result<()> {
    if let Some(text) = value {
        *text = render_text_inner(text, variables, true)?;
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
        render_optional_deferred(&mut step.command, variables)?;
        render_optional_deferred(&mut step.prompt, variables)?;
        render_optional_deferred(&mut step.prompt_file, variables)?;
        render_path(&mut step.cwd, variables)?;
        render_optional(&mut step.account, variables)?;
        render_optional(&mut step.model, variables)?;
        render_optional(&mut step.effort, variables)?;
        render_optional(&mut step.permission, variables)?;
    }
    validate(&automation)?;
    Ok(automation)
}

#[derive(Clone, Copy, Debug, Default)]
pub struct StepRange<'a> {
    pub start_at: Option<&'a str>,
    pub until: Option<&'a str>,
}

pub fn selected_step_range(steps: &[Step], range: StepRange<'_>) -> Result<(usize, usize)> {
    let start = range
        .start_at
        .map(|name| {
            steps
                .iter()
                .position(|step| step.name == name)
                .ok_or_else(|| eyre!("no automation step named {name}"))
        })
        .transpose()?
        .unwrap_or(0);
    let end = range
        .until
        .map(|name| {
            steps
                .iter()
                .position(|step| step.name == name)
                .map(|position| position + 1)
                .ok_or_else(|| eyre!("no automation step named {name}"))
        })
        .transpose()?
        .unwrap_or(steps.len());
    if start >= end {
        bail!("--start-at must not come after --until");
    }
    Ok((start, end))
}

fn automation_name(automation: &Automation, path: &Path) -> String {
    automation.name.clone().unwrap_or_else(|| {
        path.file_stem()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "automation".into())
    })
}

fn tail(text: &str, bytes: usize) -> String {
    if text.len() <= bytes {
        return text.to_owned();
    }
    let mut start = text.len() - bytes;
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
        retries: step.retries.or(defaults.retries),
        retry_delay: step.retry_delay.or(defaults.retry_delay),
        retry_backoff: step.retry_backoff.or(defaults.retry_backoff),
        retry_jitter: step.retry_jitter.or(defaults.retry_jitter),
    }
}

struct MergedStep<'a> {
    cwd: Option<&'a PathBuf>,
    account: Option<&'a String>,
    model: Option<&'a String>,
    effort: Option<&'a String>,
    permission: Option<&'a String>,
    timeout: Option<u64>,
    retries: Option<u32>,
    retry_delay: Option<u64>,
    retry_backoff: Option<bool>,
    retry_jitter: Option<bool>,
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

fn file_tail(path: &Path, bytes: usize) -> std::io::Result<Vec<u8>> {
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    use std::io::{Read as _, Seek as _, SeekFrom};
    file.seek(SeekFrom::Start(len.saturating_sub(bytes as u64)))?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail)?;
    Ok(tail)
}

#[cfg(unix)]
struct ProcessGroupGuard {
    pid: Option<rustix::process::Pid>,
}

#[cfg(unix)]
impl ProcessGroupGuard {
    fn new(child: &tokio::process::Child) -> Self {
        let pid = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(rustix::process::Pid::from_raw);
        Self { pid }
    }

    fn disarm(&mut self) {
        self.pid = None;
    }
}

#[cfg(unix)]
impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.pid {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    }
}

#[cfg(not(unix))]
struct ProcessGroupGuard;

#[cfg(not(unix))]
impl ProcessGroupGuard {
    fn new(_child: &tokio::process::Child) -> Self {
        Self
    }

    fn disarm(&mut self) {}
}

fn terminate_process_group(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    {
        if let Some(pid) = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    }
    let _ = child.start_kill();
}

async fn wait_child(
    mut child: tokio::process::Child,
    timeout_seconds: Option<u64>,
) -> Result<std::process::ExitStatus> {
    match timeout_seconds {
        Some(seconds) => {
            match tokio::time::timeout(Duration::from_secs(seconds), child.wait()).await {
                Ok(status) => Ok(status?),
                Err(_) => {
                    terminate_process_group(&mut child);
                    let _ = child.wait().await;
                    bail!("step timed out after {seconds}s")
                }
            }
        }
        None => Ok(child.wait().await?),
    }
}

fn tail_reader<R>(
    mut reader: R,
    tail_bytes: usize,
) -> tokio::task::JoinHandle<std::io::Result<Vec<u8>>>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut tail = Vec::with_capacity(tail_bytes);
        let mut buffer = [0u8; 8192];
        loop {
            let count = reader.read(&mut buffer).await?;
            if count == 0 {
                return Ok(tail);
            }
            if count >= tail_bytes {
                tail.clear();
                tail.extend_from_slice(&buffer[count - tail_bytes..count]);
                continue;
            }
            let overflow = (tail.len() + count).saturating_sub(tail_bytes);
            if overflow > 0 {
                tail.drain(..overflow);
            }
            tail.extend_from_slice(&buffer[..count]);
        }
    })
}

fn full_reader<R>(mut reader: R) -> tokio::task::JoinHandle<std::io::Result<Vec<u8>>>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut output = Vec::new();
        reader.read_to_end(&mut output).await?;
        Ok(output)
    })
}

async fn command_output(
    mut command: Command,
    timeout_seconds: Option<u64>,
    bounded: bool,
    artifact_files: Option<(&Path, &Path)>,
    output_tail_bytes: usize,
) -> Result<std::process::Output> {
    #[cfg(unix)]
    command.process_group(0);
    command.stdin(std::process::Stdio::null());
    if let Some((stdout_path, stderr_path)) = artifact_files {
        if let Some(parent) = stdout_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        command.stdout(std::fs::File::create(stdout_path)?);
        command.stderr(std::fs::File::create(stderr_path)?);
        let child = command.spawn()?;
        let mut guard = ProcessGroupGuard::new(&child);
        let status = wait_child(child, timeout_seconds).await?;
        guard.disarm();
        return Ok(std::process::Output {
            status,
            stdout: file_tail(stdout_path, output_tail_bytes)?,
            stderr: file_tail(stderr_path, output_tail_bytes)?,
        });
    }
    command.stdout(std::process::Stdio::piped());
    command.stderr(std::process::Stdio::piped());
    let mut child = command.spawn()?;
    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| eyre!("could not capture step stdout"))?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| eyre!("could not capture step stderr"))?;
    let stdout = if bounded {
        tail_reader(stdout_pipe, output_tail_bytes)
    } else {
        full_reader(stdout_pipe)
    };
    let stderr = if bounded {
        tail_reader(stderr_pipe, output_tail_bytes)
    } else {
        full_reader(stderr_pipe)
    };
    let mut guard = ProcessGroupGuard::new(&child);
    let status = wait_child(child, timeout_seconds).await?;
    guard.disarm();
    let stdout = stdout.await??;
    let stderr = stderr.await??;
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

#[derive(Clone, Copy)]
struct StepExecution<'a> {
    runner: &'a Runner,
    base: &'a Path,
    defaults: &'a StepDefaults,
    env: &'a [(String, String)],
    variables: &'a [(String, String)],
    artifact_dir: Option<&'a Path>,
    output_tail_bytes: usize,
}

async fn execute_step_once(
    context: StepExecution<'_>,
    step: &Step,
    ordinal: usize,
    attempt: u32,
) -> StepResult {
    let StepExecution {
        runner,
        base,
        defaults,
        env,
        variables,
        artifact_dir,
        output_tail_bytes,
    } = context;
    let started = Instant::now();
    let kind = step_kind(step);
    let merged = merged(step, defaults);
    let stream_artifact_files = if step.command.is_some() {
        artifact_dir.map(|dir| artifact_paths(dir, ordinal, attempt, &step.name))
    } else {
        None
    };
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
            let prompt = if let Some(prompt) = &step.prompt {
                prompt.clone()
            } else {
                let prompt_file = step.prompt_file.as_deref().unwrap_or_default();
                let prompt_path = PathBuf::from(prompt_file);
                let prompt_path = if prompt_path.is_absolute() {
                    prompt_path
                } else {
                    base.join(prompt_path)
                };
                let text = std::fs::read_to_string(&prompt_path).with_context(|| {
                    format!(
                        "could not read prompt file {} for step {}",
                        prompt_path.display(),
                        step.name
                    )
                })?;
                if text.trim().is_empty() {
                    bail!("prompt file {} is empty", prompt_path.display());
                }
                render_text_inner(&text, variables, true)?
            };
            let mut command = Command::new(&runner.executable);
            command
                .arg("--engine")
                .arg(&runner.engine)
                .arg("--config-dir")
                .arg(&runner.config)
                .arg("--data-dir")
                .arg(&runner.data)
                .arg("exec")
                .arg(prompt)
                .arg("--json");
            if let Some(session) = &step.session {
                command.arg("--session").arg(session);
            } else {
                command.arg("--cwd").arg(&cwd);
            }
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
        for (name, value) in env {
            command.env(name, value);
        }
        if let Some(step_env) = &step.env {
            for (name, value) in step_env {
                if name.is_empty() || name.contains('=') {
                    bail!(
                        "step {} has invalid environment variable name {name:?}",
                        step.name
                    );
                }
                command.env(name, render_text_inner(value, variables, true)?);
            }
        }
        command.current_dir(&cwd);
        command.kill_on_drop(true);
        let output = command_output(
            command,
            merged.timeout,
            step.command.is_some(),
            stream_artifact_files
                .as_ref()
                .map(|(stdout, stderr)| (stdout.as_path(), stderr.as_path())),
            output_tail_bytes,
        )
        .await?;
        Ok::<_, eyre::Report>((output, step.command.is_none()))
    }
    .await;

    match result {
        Ok((output, agent)) => {
            let artifact_error = if stream_artifact_files.is_some() {
                None
            } else {
                artifact_dir.and_then(|dir| {
                    write_step_artifacts(
                        dir,
                        ordinal,
                        attempt,
                        &step.name,
                        &output.stdout,
                        &output.stderr,
                    )
                    .err()
                })
            };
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
            let mut error = agent_error.or_else(|| {
                (!output.status.success()).then(|| {
                    let detail = tail(stderr.trim(), output_tail_bytes);
                    if detail.is_empty() {
                        format!("command exited with {}", output.status)
                    } else {
                        detail
                    }
                })
            });
            if let Some(artifact_error) = artifact_error {
                let artifact_error = format!("could not write step artifacts: {artifact_error}");
                error = Some(match error {
                    Some(error) => format!("{error}; {artifact_error}"),
                    None => artifact_error,
                });
            }
            StepResult {
                name: step.name.clone(),
                kind: kind.to_owned(),
                status: if error.is_none() {
                    StepStatus::Success
                } else {
                    StepStatus::Failed
                },
                exit_code: output.status.code(),
                duration_ms: started.elapsed().as_millis(),
                attempts: 1,
                stdout_tail: tail(stdout.trim(), output_tail_bytes),
                stderr_tail: tail(stderr.trim(), output_tail_bytes),
                response,
                session,
                error,
            }
        }
        Err(error) => StepResult {
            name: step.name.clone(),
            kind: kind.to_owned(),
            status: StepStatus::Failed,
            exit_code: None,
            duration_ms: started.elapsed().as_millis(),
            attempts: 1,
            stdout_tail: String::new(),
            stderr_tail: String::new(),
            response: None,
            session: None,
            error: Some(error.to_string()),
        },
    }
}

fn retry_delay_for(base: u64, backoff: bool, attempt: u32) -> u64 {
    if !backoff {
        return base;
    }
    let shift = attempt.saturating_sub(2).min(20);
    base.saturating_mul(1u64 << shift).min(300)
}

fn jitter_retry_delay(delay: u64, seed: u64) -> u64 {
    if delay <= 1 {
        return delay;
    }
    let minimum = delay.div_ceil(2);
    let range = delay - minimum + 1;
    minimum + seed % range
}

async fn execute_step(context: StepExecution<'_>, step: &Step, ordinal: usize) -> StepResult {
    let defaults = context.defaults;
    let merged = merged(step, defaults);
    let retries = merged.retries.unwrap_or(0).min(10);
    let retry_delay = merged.retry_delay.unwrap_or(0).min(300);
    let retry_backoff = merged.retry_backoff.unwrap_or(false);
    let retry_jitter = merged.retry_jitter.unwrap_or(false);
    let mut result = execute_step_once(context, step, ordinal, 1).await;
    let mut attempts = 1;
    while result.status == StepStatus::Failed && attempts <= retries {
        attempts += 1;
        let mut delay = retry_delay_for(retry_delay, retry_backoff, attempts);
        if retry_jitter {
            delay = jitter_retry_delay(delay, random_seed());
        }
        if delay > 0 {
            tokio::time::sleep(Duration::from_secs(delay)).await;
        }
        let next = execute_step_once(context, step, ordinal, attempts).await;
        result.status = next.status;
        result.exit_code = next.exit_code;
        result.duration_ms += next.duration_ms;
        result.stdout_tail = next.stdout_tail;
        result.stderr_tail = next.stderr_tail;
        result.response = next.response;
        result.session = next.session;
        result.error = next.error;
    }
    result.attempts = attempts;
    result
}

fn step_output_variables(results: &[StepResult]) -> Vec<(String, String)> {
    let mut variables = Vec::new();
    for result in results {
        let prefix = format!("steps.{}", result.name);
        variables.push((
            format!("{prefix}.status"),
            match result.status {
                StepStatus::Success => "success",
                StepStatus::Failed => "failed",
                StepStatus::Skipped => "skipped",
            }
            .to_owned(),
        ));
        variables.push((
            format!("{prefix}.exit_code"),
            result
                .exit_code
                .map(|code| code.to_string())
                .unwrap_or_default(),
        ));
        variables.push((format!("{prefix}.stdout_tail"), result.stdout_tail.clone()));
        variables.push((format!("{prefix}.stderr_tail"), result.stderr_tail.clone()));
        variables.push((
            format!("{prefix}.response"),
            result.response.clone().unwrap_or_default(),
        ));
        variables.push((
            format!("{prefix}.session"),
            result.session.clone().unwrap_or_default(),
        ));
        variables.push((
            format!("{prefix}.error"),
            result.error.clone().unwrap_or_default(),
        ));
    }
    variables
}

fn render_runtime_step(step: &Step, variables: &[(String, String)]) -> Result<Step> {
    let mut step = step.clone();
    render_optional(&mut step.command, variables)?;
    render_optional(&mut step.prompt, variables)?;
    render_optional(&mut step.prompt_file, variables)?;
    render_optional(&mut step.session, variables)?;
    Ok(step)
}

fn configuration_error_step(step: &Step, error: eyre::Report) -> StepResult {
    StepResult {
        name: step.name.clone(),
        kind: step_kind(step).to_owned(),
        status: StepStatus::Failed,
        exit_code: None,
        duration_ms: 0,
        attempts: 0,
        stdout_tail: String::new(),
        stderr_tail: String::new(),
        response: None,
        session: None,
        error: Some(error.to_string()),
    }
}

fn skipped_step(step: &Step) -> StepResult {
    StepResult {
        name: step.name.clone(),
        kind: step_kind(step).to_owned(),
        status: StepStatus::Skipped,
        exit_code: None,
        duration_ms: 0,
        attempts: 0,
        stdout_tail: String::new(),
        stderr_tail: String::new(),
        response: None,
        session: None,
        error: None,
    }
}

fn slug(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

fn artifact_paths(dir: &Path, ordinal: usize, attempt: u32, step: &str) -> (PathBuf, PathBuf) {
    let prefix = format!("{:03}-{}.attempt{}", ordinal + 1, slug(step), attempt);
    (
        dir.join(format!("{prefix}.stdout")),
        dir.join(format!("{prefix}.stderr")),
    )
}

fn write_step_artifacts(
    dir: &Path,
    ordinal: usize,
    attempt: u32,
    step: &str,
    stdout: &[u8],
    stderr: &[u8],
) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let (stdout_path, stderr_path) = artifact_paths(dir, ordinal, attempt, step);
    std::fs::write(stdout_path, stdout)?;
    std::fs::write(stderr_path, stderr)?;
    Ok(())
}

fn save_report(data: &Path, report: &RunReport, output: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = output {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, serde_json::to_vec_pretty(report)?)?;
        return Ok(path.to_owned());
    }
    let dir = data.join("automation-runs");
    std::fs::create_dir_all(&dir)?;
    let slug = slug(&report.automation);
    let path = dir.join(format!(
        "{}-{slug}.json",
        Utc::now().format("%Y%m%dT%H%M%S%.3fZ")
    ));
    let bytes = serde_json::to_vec_pretty(report)?;
    std::fs::write(&path, bytes)?;
    Ok(path)
}

pub async fn run_file(runner: &Runner, path: &Path, json: bool) -> Result<i32> {
    run_file_with_variables(
        runner,
        path,
        json,
        &[],
        &[],
        StepRange::default(),
        None,
        None,
        false,
    )
    .await
}

pub fn plan_file(path: &Path, variables: &[(String, String)]) -> Result<(Automation, String)> {
    let automation = render_variables(&load(path)?, variables)?;
    let name = automation_name(&automation, path);
    Ok((automation, name))
}

#[allow(clippy::too_many_arguments)]
pub async fn run_file_with_variables(
    runner: &Runner,
    path: &Path,
    json: bool,
    variables: &[(String, String)],
    env: &[(String, String)],
    step_range: StepRange<'_>,
    report_output: Option<&Path>,
    resume_report: Option<&Path>,
    capture_artifacts: bool,
) -> Result<i32> {
    let started = Instant::now();
    let (automation, name) = plan_file(path, variables)?;
    let (mut step_start, step_end) = selected_step_range(&automation.steps, step_range)?;
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    let artifact_dir = capture_artifacts.then(|| {
        runner.data.join("automation-artifacts").join(format!(
            "{}-{}",
            Utc::now().format("%Y%m%dT%H%M%S%.3fZ"),
            uuid::Uuid::new_v4()
        ))
    });
    let output_tail_bytes = automation.output_tail_bytes.unwrap_or(OUTPUT_TAIL_BYTES);
    let mut results = Vec::new();
    if let Some(resume_report) = resume_report {
        let bytes = std::fs::read(resume_report)
            .with_context(|| format!("could not read resume report {}", resume_report.display()))?;
        let prior: RunReport = serde_json::from_slice(&bytes).with_context(|| {
            format!("could not parse resume report {}", resume_report.display())
        })?;
        if prior.automation != name {
            bail!(
                "resume report is for automation {}, not {}",
                prior.automation,
                name
            );
        }
        let Some(failed_index) = prior
            .steps
            .iter()
            .position(|step| step.status == StepStatus::Failed)
        else {
            bail!("resume report has no failed step to resume from");
        };
        let failed_name = &prior.steps[failed_index].name;
        let Some(resume_index) = automation
            .steps
            .iter()
            .position(|step| step.name == *failed_name)
        else {
            bail!("resume report step {failed_name} is not in this automation");
        };
        if prior.steps.len() < resume_index
            || !prior.steps[..resume_index]
                .iter()
                .zip(&automation.steps[..resume_index])
                .all(|(prior, current)| prior.name == current.name)
        {
            bail!("resume report does not match the automation step order");
        }
        results.extend(prior.steps[..resume_index].iter().cloned());
        step_start = resume_index;
    }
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
    let mut index = step_start;
    while index < step_end {
        let step = &automation.steps[index];
        if !step.parallel {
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
                index += 1;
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
            let mut runtime_variables = variables.to_vec();
            runtime_variables.extend(step_output_variables(&results));
            let result = match render_runtime_step(step, &runtime_variables) {
                Ok(rendered) => {
                    execute_step(
                        StepExecution {
                            runner,
                            base,
                            defaults: &automation.defaults,
                            env,
                            variables: &runtime_variables,
                            artifact_dir: artifact_dir.as_deref(),
                            output_tail_bytes,
                        },
                        &rendered,
                        index,
                    )
                    .await
                }
                Err(error) => configuration_error_step(step, error),
            };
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
            index += 1;
            continue;
        }

        let group_start = index;
        while index < step_end && automation.steps[index].parallel {
            index += 1;
        }
        let group = &automation.steps[group_start..index];
        let mut runtime_variables = variables.to_vec();
        runtime_variables.extend(step_output_variables(&results));
        let mut group_results: Vec<Option<StepResult>> = (0..group.len()).map(|_| None).collect();
        let mut rendered_steps = Vec::new();
        for (offset, step) in group.iter().enumerate() {
            let should_run = match step.when {
                When::Always => true,
                When::Success => !failed_before,
                When::Failure => failed_before,
            };
            if !should_run {
                group_results[offset] = Some(skipped_step(step));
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
            match render_runtime_step(step, &runtime_variables) {
                Ok(rendered) => rendered_steps.push((offset, rendered)),
                Err(error) => {
                    group_results[offset] = Some(configuration_error_step(step, error));
                }
            }
        }
        let defaults = &automation.defaults;
        let runtime_variables = &runtime_variables;
        let artifact_dir = artifact_dir.as_deref();
        let parallel_limit = automation.parallel_limit.unwrap_or(usize::MAX);
        for chunk in rendered_steps.chunks(parallel_limit) {
            let tasks = chunk.iter().map(|(offset, rendered)| {
                let offset = *offset;
                async move {
                    (
                        offset,
                        execute_step(
                            StepExecution {
                                runner,
                                base,
                                defaults,
                                env,
                                variables: runtime_variables,
                                artifact_dir,
                                output_tail_bytes,
                            },
                            rendered,
                            group_start + offset,
                        )
                        .await,
                    )
                }
            });
            for (offset, result) in futures_util::future::join_all(tasks).await {
                group_results[offset] = Some(result);
            }
        }
        for result in group_results {
            let result = result.expect("every parallel step produced a result");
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
    }
    let success = results
        .iter()
        .all(|result| result.status != StepStatus::Failed);
    let report = RunReport {
        automation: name,
        path: path.to_owned(),
        success,
        duration_ms: started.elapsed().as_millis(),
        artifacts: artifact_dir.clone(),
        steps: results,
    };
    let report_path = save_report(&runner.data, &report, report_output)?;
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

fn jitter_delay(interval: Duration, percent: u8, seed: u64) -> Duration {
    if percent == 0 {
        return Duration::ZERO;
    }
    let scale = seed as f64 / u64::MAX as f64;
    interval.mul_f64(f64::from(percent) / 100.0 * scale)
}

fn random_seed() -> u64 {
    let bytes = uuid::Uuid::new_v4().into_bytes();
    u64::from_le_bytes(bytes[..8].try_into().expect("uuid has eight bytes"))
}

pub async fn serve_once(runner: &Runner, json: bool) -> Result<i32> {
    let mut automations = Vec::new();
    for path in list(&runner.config)? {
        let automation = load(&path)?;
        if automation.every.is_some() {
            automations.push(path);
        }
    }
    if automations.is_empty() {
        bail!("no automations with an every interval are installed");
    }
    let mut failed = false;
    for path in automations {
        if run_file(runner, &path, json).await? != 0 {
            failed = true;
        }
    }
    Ok(if failed { 1 } else { 0 })
}

pub async fn serve(
    runner: &Runner,
    json: bool,
    max_runs: Option<u64>,
    skip_initial: bool,
    jitter: u8,
) -> Result<()> {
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
            let startup_jitter = jitter_delay(interval, jitter, random_seed());
            if !startup_jitter.is_zero() {
                tokio::time::sleep(startup_jitter).await;
            }
            if skip_initial {
                tokio::time::sleep(interval).await;
            }
            if let Some(max_runs) = max_runs {
                for run in 0..max_runs {
                    let started = Instant::now();
                    let _ = run_file(&runner, &path, json).await;
                    if run + 1 < max_runs {
                        let elapsed = started.elapsed();
                        if elapsed < interval {
                            tokio::time::sleep(interval - elapsed).await;
                        }
                    }
                }
                return;
            }
            loop {
                let started = Instant::now();
                let _ = run_file(&runner, &path, json).await;
                let elapsed = started.elapsed();
                if elapsed < interval {
                    tokio::time::sleep(interval - elapsed).await;
                }
            }
        });
    }
    if max_runs.is_some() {
        let count = tasks.len();
        for _ in 0..count {
            if let Some(result) = tasks.join_next().await {
                result?;
            }
        }
        return Ok(());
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

    #[test]
    fn calculates_bounded_startup_jitter() {
        let interval = Duration::from_secs(20);
        assert_eq!(jitter_delay(interval, 0, u64::MAX), Duration::ZERO);
        assert!(jitter_delay(interval, 50, 0) <= Duration::from_secs(10));
        assert!(jitter_delay(interval, 50, u64::MAX) <= Duration::from_secs(10));
        assert!(jitter_delay(interval, 100, u64::MAX) <= interval);
    }

    #[test]
    fn parses_and_calculates_retry_backoff() {
        let automation: Automation = toml::from_str(
            r##"
name = "backoff"
[defaults]
retry_backoff = true
retry_jitter = true
[[step]]
name = "flaky"
command = "test -f ready"
retries = 3
retry_delay = 5
"##,
        )
        .unwrap();
        validate(&automation).unwrap();
        assert_eq!(automation.defaults.retry_backoff, Some(true));
        assert_eq!(automation.defaults.retry_jitter, Some(true));
        assert_eq!(retry_delay_for(5, false, 4), 5);
        assert_eq!(retry_delay_for(5, true, 2), 5);
        assert_eq!(retry_delay_for(5, true, 3), 10);
        assert_eq!(retry_delay_for(5, true, 4), 20);
        assert_eq!(retry_delay_for(200, true, 3), 300);
        assert_eq!(jitter_retry_delay(0, u64::MAX), 0);
        assert_eq!(jitter_retry_delay(1, u64::MAX), 1);
        for seed in [0, 1, u64::MAX / 2, u64::MAX] {
            let jittered = jitter_retry_delay(10, seed);
            assert!((5..=10).contains(&jittered), "{jittered}");
        }
    }
}

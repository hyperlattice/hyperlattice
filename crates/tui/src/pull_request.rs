use crate::picker::{Item, Kind, Purpose, Spec};
use chrono::{DateTime, Utc};
use hl_core::{Notice, NoticeLevel, SessionId};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

pub(crate) const WATCH_INTERVAL: Duration = Duration::from_secs(120);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(15 * 60);
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_CONSECUTIVE_FAILURES: u32 = 8;
const BASE_FIELDS: &str = "number,title,url,state,isDraft,mergeable,mergeStateStatus,reviewDecision,statusCheckRollup,updatedAt";
const AUTO_MERGE_FIELDS: &str = "number,title,url,state,isDraft,mergeable,mergeStateStatus,reviewDecision,statusCheckRollup,autoMergeRequest,updatedAt";
const FIELDS: &str = "number,title,url,state,isDraft,mergeable,mergeStateStatus,reviewDecision,statusCheckRollup,autoMergeRequest,isInMergeQueue,updatedAt";
pub(crate) const ACTION_APPROVE: &str = "pull-request-action:approve";
pub(crate) const ACTION_MERGE: &str = "pull-request-action:merge";
pub(crate) const ACTION_AUTO_MERGE: &str = "pull-request-action:auto-merge";
pub(crate) const ACTION_DISABLE_AUTO_MERGE: &str = "pull-request-action:disable-auto-merge";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CheckState {
    Passed,
    Failed,
    Pending,
    Skipped,
}

impl CheckState {
    fn label(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Pending => "pending",
            Self::Skipped => "skipped",
        }
    }
}

fn check_state(entry: &Value) -> CheckState {
    let field = |name: &str| {
        entry
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_uppercase()
    };
    let status = field("status");
    let state = field("state");
    if status.is_empty() && !state.is_empty() {
        match state.as_str() {
            "SUCCESS" => CheckState::Passed,
            "FAILURE" | "ERROR" => CheckState::Failed,
            _ => CheckState::Pending,
        }
    } else if !status.is_empty() && status != "COMPLETED" {
        CheckState::Pending
    } else {
        match field("conclusion").as_str() {
            "SUCCESS" => CheckState::Passed,
            "NEUTRAL" | "SKIPPED" | "STALE" => CheckState::Skipped,
            "" => CheckState::Pending,
            _ => CheckState::Failed,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CheckDetail {
    pub name: String,
    pub state: String,
    pub url: Option<String>,
}

impl CheckDetail {
    fn parse(entry: &Value) -> Self {
        let text = |name: &str| {
            entry
                .get(name)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };
        let name = text("name")
            .or_else(|| text("context"))
            .or_else(|| text("workflowName"))
            .unwrap_or_else(|| "check".into());
        let url = text("detailsUrl")
            .or_else(|| text("targetUrl"))
            .or_else(|| text("url"));
        Self {
            name,
            state: check_state(entry).label().into(),
            url,
        }
    }

    fn needs_attention(&self) -> bool {
        matches!(self.state.as_str(), "failed" | "pending")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Checks {
    pub passed: usize,
    pub failed: usize,
    pub pending: usize,
    pub skipped: usize,
}

impl Checks {
    fn total(&self) -> usize {
        self.passed + self.failed + self.pending + self.skipped
    }

    fn settled_green(&self) -> bool {
        self.total() > 0 && self.failed == 0 && self.pending == 0
    }

    pub fn summary(&self) -> String {
        if self.total() == 0 {
            return "no checks".into();
        }
        [
            (self.failed, "failed"),
            (self.pending, "pending"),
            (self.passed, "passed"),
            (self.skipped, "skipped"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, label)| format!("{count} {label}"))
        .collect::<Vec<_>>()
        .join(", ")
    }

    fn record(&mut self, entry: &Value) {
        let bucket = match check_state(entry) {
            CheckState::Passed => &mut self.passed,
            CheckState::Failed => &mut self.failed,
            CheckState::Pending => &mut self.pending,
            CheckState::Skipped => &mut self.skipped,
        };
        *bucket += 1;
    }
}

/// Reruns report every attempt; only the newest attempt of a check counts.
fn check_identity(entry: &Value) -> Option<String> {
    let field = |name: &str| entry.get(name).and_then(Value::as_str).unwrap_or_default();
    let name = Some(field("name"))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| field("context"));
    (!name.is_empty()).then(|| {
        format!(
            "{}\u{0}{}\u{0}{name}",
            field("__typename"),
            field("workflowName")
        )
    })
}

/// A queued attempt without a start time is the newer rerun; a finished one without it is not.
fn check_started(entry: &Value) -> &str {
    let started = ["startedAt", "completedAt", "createdAt"]
        .into_iter()
        .filter_map(|name| entry.get(name).and_then(Value::as_str))
        .find(|at| !at.is_empty() && !at.starts_with("0001-"));
    let field = |name: &str| {
        entry
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_uppercase()
    };
    let status = field("status");
    let waiting = if status.is_empty() {
        matches!(field("state").as_str(), "PENDING" | "EXPECTED")
    } else {
        status != "COMPLETED"
    };
    started.unwrap_or(if waiting { "~" } else { "" })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PullRequest {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub state: String,
    pub draft: bool,
    pub mergeable: Option<String>,
    pub merge_state: Option<String>,
    pub review: Option<String>,
    pub auto_merge_method: Option<String>,
    pub in_merge_queue: bool,
    pub checks: Checks,
    pub check_details: Vec<CheckDetail>,
    pub updated: Option<DateTime<Utc>>,
}

impl PullRequest {
    pub fn parse(json: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(json)
            .map_err(|error| format!("gh returned unreadable pull request data: {error}"))?;
        let text = |name: &str| {
            value
                .get(name)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };
        let number = value
            .get("number")
            .and_then(Value::as_u64)
            .ok_or("gh returned pull request data without a number")?;
        let mut checks = Checks::default();
        let mut check_details = Vec::new();
        let mut latest: HashMap<String, &Value> = HashMap::new();
        for entry in value
            .get("statusCheckRollup")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            match check_identity(entry) {
                Some(identity) => {
                    let slot = latest.entry(identity).or_insert(entry);
                    if check_started(entry) >= check_started(slot) {
                        *slot = entry;
                    }
                }
                None => {
                    checks.record(entry);
                    check_details.push(CheckDetail::parse(entry));
                }
            }
        }
        for entry in latest.into_values() {
            checks.record(entry);
            check_details.push(CheckDetail::parse(entry));
        }
        check_details.sort_by(|left, right| {
            left.name
                .cmp(&right.name)
                .then_with(|| left.state.cmp(&right.state))
        });
        Ok(Self {
            number,
            title: text("title").unwrap_or_default(),
            url: text("url").unwrap_or_default(),
            state: text("state")
                .unwrap_or_else(|| "OPEN".into())
                .to_ascii_uppercase(),
            draft: value
                .get("isDraft")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            mergeable: text("mergeable").map(|text| text.to_ascii_uppercase()),
            merge_state: text("mergeStateStatus").map(|text| text.to_ascii_uppercase()),
            review: text("reviewDecision").map(|text| text.to_ascii_uppercase()),
            auto_merge_method: value
                .get("autoMergeRequest")
                .and_then(|request| request.get("mergeMethod"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|method| !method.is_empty())
                .map(|method| method.to_ascii_uppercase()),
            in_merge_queue: value
                .get("isInMergeQueue")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            checks,
            check_details,
            updated: text("updatedAt")
                .and_then(|text| DateTime::parse_from_rfc3339(&text).ok())
                .map(|at| at.with_timezone(&Utc)),
        })
    }

    fn action_target(&self) -> String {
        if self.url.is_empty() {
            self.number.to_string()
        } else {
            self.url.clone()
        }
    }

    fn auto_merge_would_be_immediate(&self) -> bool {
        matches!(
            self.merge_state.as_deref(),
            Some("CLEAN" | "HAS_HOOKS" | "UNSTABLE")
        )
    }

    fn finished(&self) -> bool {
        matches!(self.state.as_str(), "MERGED" | "CLOSED")
    }

    pub fn state_label(&self) -> String {
        match self.state.as_str() {
            "OPEN" if self.draft => "draft".into(),
            "OPEN" => "open".into(),
            "MERGED" => "merged".into(),
            "CLOSED" => "closed".into(),
            other => other.to_ascii_lowercase(),
        }
    }

    pub fn review_label(&self) -> String {
        match self.review.as_deref() {
            Some("APPROVED") => "approved".into(),
            Some("CHANGES_REQUESTED") => "changes requested".into(),
            Some("REVIEW_REQUIRED") => "review required".into(),
            Some(other) => other.to_ascii_lowercase().replace('_', " "),
            None => "no review decision".into(),
        }
    }

    fn known_mergeable(&self) -> Option<&str> {
        self.mergeable
            .as_deref()
            .filter(|mergeable| *mergeable != "UNKNOWN")
    }

    pub fn mergeable_label(&self) -> String {
        let base = match self.mergeable.as_deref() {
            Some("MERGEABLE") => "mergeable".to_owned(),
            Some("CONFLICTING") => "has conflicts".to_owned(),
            Some("UNKNOWN") | None => "mergeability unknown".to_owned(),
            Some(other) => other.to_ascii_lowercase(),
        };
        match self.merge_state.as_deref() {
            Some("UNKNOWN") | None => base,
            Some(state) => format!("{base} ({})", state.to_ascii_lowercase().replace('_', " ")),
        }
    }

    pub fn status_line(&self) -> String {
        let mut parts = vec![self.state_label()];
        if !self.finished() {
            parts.push(self.mergeable_label());
            parts.push(self.review_label());
        }
        parts.push(format!("checks: {}", self.checks.summary()));
        parts.join(" · ")
    }

    fn heading(&self) -> String {
        if self.title.is_empty() {
            format!("PR #{}", self.number)
        } else {
            format!("PR #{} {}", self.number, self.title)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Problem {
    GhMissing,
    Unauthenticated,
    NoRemote,
    NotRepository,
    DetachedHead,
    TimedOut,
    MissingDirectory(PathBuf),
    Failed(String),
}

impl Problem {
    pub fn message(&self) -> String {
        match self {
            Self::GhMissing => {
                "GitHub CLI (gh) is not installed; install it from https://cli.github.com/".into()
            }
            Self::Unauthenticated => "GitHub CLI is not signed in; run `gh auth login`".into(),
            Self::NoRemote => "this repository has no GitHub remote".into(),
            Self::NotRepository => "this chat's folder is not a Git repository".into(),
            Self::DetachedHead => "HEAD is detached; check out a branch first".into(),
            Self::TimedOut => "gh did not answer in time".into(),
            Self::MissingDirectory(cwd) => {
                format!("this chat's folder {} no longer exists", cwd.display())
            }
            Self::Failed(message) => message.clone(),
        }
    }

    fn transient(&self) -> bool {
        matches!(self, Self::TimedOut | Self::Failed(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Lookup {
    Found(Box<PullRequest>),
    Missing { branch: String },
    Unavailable(Problem),
}

#[derive(Clone, Debug)]
pub(crate) struct Client {
    gh: PathBuf,
    timeout: Duration,
}

impl Client {
    pub fn new(gh: PathBuf) -> Self {
        Self {
            gh,
            timeout: LOOKUP_TIMEOUT,
        }
    }

    #[cfg(test)]
    fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub async fn lookup(&self, cwd: &Path) -> Lookup {
        if !cwd.is_dir() {
            return Lookup::Unavailable(Problem::MissingDirectory(cwd.to_owned()));
        }
        let branch = match self.current_branch(cwd).await {
            Ok(branch) => branch,
            Err(problem) => return Lookup::Unavailable(problem),
        };
        match self.git(cwd, &["remote"]).await {
            Ok(output) if output.status.success() => {
                if String::from_utf8_lossy(&output.stdout).trim().is_empty() {
                    return Lookup::Unavailable(Problem::NoRemote);
                }
            }
            Ok(output) => return Lookup::Unavailable(Problem::Failed(first_line(&output.stderr))),
            Err(problem) => return Lookup::Unavailable(problem),
        }
        let mut fields = FIELDS;
        let mut output = match self.view(cwd, fields).await {
            Ok(output) => output,
            Err(problem) => return Lookup::Unavailable(problem),
        };
        while !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let Some(retry_fields) = fallback_fields(fields, &stderr) else {
                break;
            };
            fields = retry_fields;
            output = match self.view(cwd, fields).await {
                Ok(output) => output,
                Err(problem) => return Lookup::Unavailable(problem),
            };
        }
        if output.status.success() {
            return match PullRequest::parse(&String::from_utf8_lossy(&output.stdout)) {
                Ok(pull_request) => Lookup::Found(Box::new(pull_request)),
                Err(message) => Lookup::Unavailable(Problem::Failed(message)),
            };
        }
        classify_failure(branch, &String::from_utf8_lossy(&output.stderr))
    }

    async fn view(&self, cwd: &Path, fields: &str) -> Result<std::process::Output, Problem> {
        let mut command = hl_engine::process::command(&self.gh);
        command
            .current_dir(cwd)
            .args(["pr", "view", "--json", fields])
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        match tokio::time::timeout(self.timeout, command.output()).await {
            Err(_) => Err(Problem::TimedOut),
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                Err(Problem::GhMissing)
            }
            Ok(Err(error)) => Err(Problem::Failed(format!("Could not run gh: {error}"))),
            Ok(Ok(output)) => Ok(output),
        }
    }

    async fn current_branch(&self, cwd: &Path) -> Result<String, Problem> {
        let output = self
            .git(cwd, &["symbolic-ref", "--quiet", "--short", "HEAD"])
            .await?;
        if output.status.success() {
            let branch = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            return if branch.is_empty() {
                Err(Problem::DetachedHead)
            } else {
                Ok(branch)
            };
        }
        let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
        if stderr.contains("not a git repository") {
            Err(Problem::NotRepository)
        } else if output.status.code() == Some(1) {
            Err(Problem::DetachedHead)
        } else {
            Err(Problem::Failed(first_line(&output.stderr)))
        }
    }

    async fn git(&self, cwd: &Path, args: &[&str]) -> Result<std::process::Output, Problem> {
        let mut command = tokio::process::Command::from(hl_engine::process::git_command());
        command
            .current_dir(cwd)
            .args(args)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        match tokio::time::timeout(self.timeout, command.output()).await {
            Err(_) => Err(Problem::TimedOut),
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                Err(Problem::Failed("git is not installed".into()))
            }
            Ok(Err(error)) => Err(Problem::Failed(format!("Could not run git: {error}"))),
            Ok(Ok(output)) => Ok(output),
        }
    }
}

fn fallback_fields(fields: &str, stderr: &str) -> Option<&'static str> {
    if fields == FIELDS && stderr.contains("Unknown JSON field: \"isInMergeQueue\"") {
        Some(AUTO_MERGE_FIELDS)
    } else if fields != BASE_FIELDS && stderr.contains("Unknown JSON field: \"autoMergeRequest\"") {
        Some(BASE_FIELDS)
    } else {
        None
    }
}

fn first_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("command failed without output")
        .to_owned()
}

fn classify_failure(branch: String, stderr: &str) -> Lookup {
    let lower = stderr.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|needle| lower.contains(needle));
    if has(&[
        "no pull requests found",
        "no open pull requests",
        "could not find pull request",
    ]) {
        Lookup::Missing { branch }
    } else if has(&[
        "gh auth login",
        "not logged in",
        "authentication required",
        "bad credentials",
        "http 401",
    ]) {
        Lookup::Unavailable(Problem::Unauthenticated)
    } else if has(&[
        "no git remotes",
        "none of the git remotes",
        "not a github repository",
    ]) {
        Lookup::Unavailable(Problem::NoRemote)
    } else {
        Lookup::Unavailable(Problem::Failed(first_line(stderr.as_bytes())))
    }
}

pub(crate) fn status_view(
    lookup: Lookup,
    watching: bool,
    cwd: std::path::PathBuf,
) -> Result<Spec, Notice> {
    let pull_request = match lookup {
        Lookup::Found(pull_request) => pull_request,
        Lookup::Missing { branch } => {
            return Err(Notice {
                level: NoticeLevel::Info,
                text: format!("No pull request for branch {branch}; create one with /pr."),
            });
        }
        Lookup::Unavailable(problem) => {
            return Err(Notice {
                level: NoticeLevel::Warning,
                text: format!("Could not load the pull request: {}.", problem.message()),
            });
        }
    };
    let row = |label: &str, value: String| {
        let text = format!("{label}: {value}");
        Item::new(text.clone(), text).detail("Enter copies")
    };
    let mut items = vec![
        Item::new(pull_request.heading(), pull_request.heading()).detail("Enter copies"),
        Item::new(pull_request.url.clone(), pull_request.url.clone()).detail("Enter copies"),
        row("State", pull_request.state_label()),
        row("Mergeability", pull_request.mergeable_label()),
        row("Review", pull_request.review_label()),
        row("Checks", pull_request.checks.summary()),
    ];
    let mut ordered_checks: Vec<_> = pull_request.check_details.iter().collect();
    ordered_checks.sort_by_key(|check| !check.needs_attention());
    for check in ordered_checks.iter().take(8) {
        let text = format!("Check: {} — {}", check.name, check.state);
        let value = check.url.clone().unwrap_or_else(|| text.clone());
        items.push(Item::new(value, text).detail(if check.url.is_some() {
            "Enter copies the check link"
        } else {
            "Enter copies"
        }));
    }
    if ordered_checks.len() > 8 {
        items.push(row(
            "More checks",
            format!("{} not shown", ordered_checks.len() - 8),
        ));
    }
    if pull_request.in_merge_queue {
        let detail = pull_request
            .auto_merge_method
            .as_ref()
            .map(|method| format!(" ({})", method.to_ascii_lowercase().replace('_', " ")))
            .unwrap_or_default();
        items.push(row(
            "Auto-merge",
            format!("queued in the merge queue{detail}"),
        ));
    } else if let Some(method) = &pull_request.auto_merge_method {
        items.push(row(
            "Auto-merge",
            format!(
                "enabled ({})",
                method.to_ascii_lowercase().replace('_', " ")
            ),
        ));
    }
    if let Some(updated) = pull_request.updated {
        items.push(row(
            "Updated",
            updated.format("%Y-%m-%d %H:%M UTC").to_string(),
        ));
    }
    items.push(row(
        "Watch",
        if watching {
            "on (/pr-watch off stops)".into()
        } else {
            "off (/pr-watch starts)".into()
        },
    ));
    if pull_request.state == "OPEN" {
        if pull_request.review.as_deref() != Some("APPROVED") {
            items.push(
                Item::new(ACTION_APPROVE, "Approve this pull request")
                    .detail("Enter asks for confirmation"),
            );
        }
        if !pull_request.in_merge_queue {
            if pull_request.auto_merge_method.is_some() {
                items.push(
                    Item::new(ACTION_DISABLE_AUTO_MERGE, "Disable auto-merge")
                        .detail("Enter asks for confirmation"),
                );
            } else if !pull_request.draft {
                items.push(
                    Item::new(ACTION_MERGE, "Merge this pull request")
                        .detail("Enter chooses a merge method"),
                );
                if !pull_request.auto_merge_would_be_immediate() {
                    items.push(
                        Item::new(ACTION_AUTO_MERGE, "Enable auto-merge")
                            .detail("Enter chooses a merge method"),
                    );
                }
            }
        }
    }
    Ok(Spec {
        title: format!("Pull request #{}", pull_request.number),
        kind: Kind::List(items),
        purpose: Purpose::PullRequestStatus {
            cwd,
            target: pull_request.action_target(),
        },
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Step {
    pub notice: Option<Notice>,
    pub next: Option<Duration>,
}

#[derive(Debug, Default)]
pub(crate) struct Tracker {
    last: Option<PullRequest>,
    known_merge: Option<(Option<String>, Option<String>)>,
    failures: u32,
}

impl Tracker {
    pub fn observe(&mut self, lookup: Lookup, interval: Duration) -> Step {
        match lookup {
            Lookup::Found(pull_request) => self.found(*pull_request, interval),
            Lookup::Missing { branch } => {
                let text = match &self.last {
                    Some(last) => format!(
                        "PR #{} is no longer linked to branch {branch}; stopped watching.",
                        last.number
                    ),
                    None => format!(
                        "No pull request for branch {branch}; create one with /pr before watching."
                    ),
                };
                stop(NoticeLevel::Warning, text)
            }
            Lookup::Unavailable(problem) if !problem.transient() => stop(
                NoticeLevel::Warning,
                format!("Stopped watching the pull request: {}.", problem.message()),
            ),
            Lookup::Unavailable(problem) => {
                self.failures += 1;
                if self.failures >= MAX_CONSECUTIVE_FAILURES {
                    return stop(
                        NoticeLevel::Warning,
                        format!(
                            "Stopped watching the pull request after {} failed checks: {}.",
                            self.failures,
                            problem.message()
                        ),
                    );
                }
                let notice = (self.failures == 1).then(|| Notice {
                    level: NoticeLevel::Warning,
                    text: format!(
                        "Pull request watch could not refresh: {}; retrying quietly.",
                        problem.message()
                    ),
                });
                let delay = interval
                    .saturating_mul(1 << self.failures.min(8))
                    .min(MAX_RETRY_DELAY.max(interval));
                Step {
                    notice,
                    next: Some(delay),
                }
            }
        }
    }

    fn found(&mut self, pull_request: PullRequest, interval: Duration) -> Step {
        let recovered = std::mem::take(&mut self.failures) > 0;
        let replaced = self
            .last
            .as_ref()
            .filter(|last| last.number != pull_request.number)
            .map(|last| last.number);
        if replaced.is_some() {
            self.last = None;
            self.known_merge = None;
        }
        let notice = match &self.last {
            None if pull_request.finished() => Some(Notice {
                level: NoticeLevel::Info,
                text: format!(
                    "{} is already {}; nothing to watch.",
                    pull_request.heading(),
                    pull_request.state_label()
                ),
            }),
            None => Some(Notice {
                level: NoticeLevel::Info,
                text: match replaced {
                    Some(old) => format!(
                        "Branch now links {} instead of PR #{old}: {}.",
                        pull_request.heading(),
                        pull_request.status_line()
                    ),
                    None => format!(
                        "Watching {}: {}.",
                        pull_request.heading(),
                        pull_request.status_line()
                    ),
                },
            }),
            Some(last) => changes(&self.comparable(last), &pull_request)
                .map(|(level, summary)| {
                    let suffix = if pull_request.finished() {
                        "; stopped watching"
                    } else {
                        ""
                    };
                    Notice {
                        level,
                        text: format!("{}: {summary}{suffix}.", pull_request.heading()),
                    }
                })
                .or_else(|| {
                    recovered.then(|| Notice {
                        level: NoticeLevel::Info,
                        text: format!(
                            "Pull request watch recovered: {}.",
                            pull_request.status_line()
                        ),
                    })
                }),
        };
        let next = (!pull_request.finished()).then_some(interval);
        if pull_request.known_mergeable().is_some() {
            self.known_merge = Some((
                pull_request.mergeable.clone(),
                pull_request.merge_state.clone(),
            ));
        }
        self.last = Some(pull_request);
        Step { notice, next }
    }
}

impl Tracker {
    fn comparable(&self, last: &PullRequest) -> PullRequest {
        let mut before = last.clone();
        if let Some((mergeable, merge_state)) = &self.known_merge {
            before.mergeable.clone_from(mergeable);
            before.merge_state.clone_from(merge_state);
        }
        before
    }
}

fn stop(level: NoticeLevel, text: String) -> Step {
    Step {
        notice: Some(Notice { level, text }),
        next: None,
    }
}

fn changes(before: &PullRequest, after: &PullRequest) -> Option<(NoticeLevel, String)> {
    let mut parts = Vec::new();
    let mut worse = false;
    let mut better = false;
    if before.state_label() != after.state_label() {
        parts.push(format!(
            "{} → {}",
            before.state_label(),
            after.state_label()
        ));
        worse |= after.state == "CLOSED";
        better |= after.state == "MERGED";
    }
    if before.review != after.review {
        parts.push(format!(
            "review {} → {}",
            before.review_label(),
            after.review_label()
        ));
        worse |= after.review.as_deref() == Some("CHANGES_REQUESTED");
        better |= after.review.as_deref() == Some("APPROVED");
    }
    if before.checks.failed != after.checks.failed
        || (before.checks.pending > 0) != (after.checks.pending > 0)
        || (before.checks.total() > 0) != (after.checks.total() > 0)
    {
        parts.push(format!(
            "checks {} → {}",
            before.checks.summary(),
            after.checks.summary()
        ));
        worse |= after.checks.failed > 0 && after.checks.failed != before.checks.failed;
        better |= after.checks.settled_green();
    }
    if let Some(new) = after.known_mergeable()
        && before
            .known_mergeable()
            .map_or(new == "CONFLICTING", |old| old != new)
    {
        parts.push(format!(
            "{} → {}",
            before.mergeable_label(),
            after.mergeable_label()
        ));
        worse |= new == "CONFLICTING";
    }
    if parts.is_empty() {
        return None;
    }
    let level = if worse {
        NoticeLevel::Warning
    } else if better {
        NoticeLevel::Success
    } else {
        NoticeLevel::Info
    };
    Some((level, parts.join("; ")))
}

async fn watch(
    client: Client,
    cwd: PathBuf,
    interval: Duration,
    notify: impl Fn(Notice) + Send + 'static,
) {
    let mut tracker = Tracker::default();
    loop {
        let lookup = client.lookup(&cwd).await;
        let step = tracker.observe(lookup, interval);
        if let Some(notice) = step.notice {
            notify(notice);
        }
        match step.next {
            Some(delay) => tokio::time::sleep(delay).await,
            None => break,
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Watches {
    tasks: HashMap<SessionId, (PathBuf, tokio::task::JoinHandle<()>)>,
}

impl Watches {
    pub fn is_watching(&mut self, session: SessionId) -> bool {
        self.tasks.retain(|_, (_, task)| !task.is_finished());
        self.tasks.contains_key(&session)
    }

    pub fn is_watching_dir(&mut self, session: SessionId, cwd: &Path) -> bool {
        self.is_watching(session) && self.tasks[&session].0 == cwd
    }

    pub fn start(
        &mut self,
        session: SessionId,
        cwd: PathBuf,
        client: Client,
        interval: Duration,
        notify: impl Fn(Notice) + Send + 'static,
    ) -> bool {
        if self.is_watching_dir(session, &cwd) {
            return false;
        }
        self.stop(session);
        let task = tokio::spawn(watch(client, cwd.clone(), interval, notify));
        self.tasks.insert(session, (cwd, task));
        true
    }

    pub fn rename(&mut self, old: SessionId, new: SessionId) {
        if old != new
            && let Some(watch) = self.tasks.remove(&old)
        {
            self.stop(new);
            self.tasks.insert(new, watch);
        }
    }

    pub fn stop(&mut self, session: SessionId) -> bool {
        let watching = self.is_watching(session);
        if let Some((_, task)) = self.tasks.remove(&session) {
            task.abort();
        }
        watching
    }
}

impl Drop for Watches {
    fn drop(&mut self) {
        for (_, task) in self.tasks.values() {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr_json(state: &str, review: &str, checks: &str) -> String {
        format!(
            r#"{{"number":42,"title":"Add watcher","url":"https://github.com/acme/widgets/pull/42","state":"{state}","isDraft":false,"mergeable":"MERGEABLE","mergeStateStatus":"BLOCKED","reviewDecision":"{review}","statusCheckRollup":[{checks}],"autoMergeRequest":null,"updatedAt":"2026-12-14T16:40:00Z"}}"#
        )
    }

    const PENDING: &str =
        r#"{"__typename":"CheckRun","name":"test","status":"IN_PROGRESS","conclusion":""}"#;
    const PASSED: &str =
        r#"{"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"SUCCESS"}"#;
    const FAILED: &str =
        r#"{"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"FAILURE"}"#;
    const CONTEXT_OK: &str = r#"{"__typename":"StatusContext","context":"ci","state":"SUCCESS"}"#;

    fn found(state: &str, review: &str, checks: &str) -> Lookup {
        Lookup::Found(Box::new(
            PullRequest::parse(&pr_json(state, review, checks)).unwrap(),
        ))
    }

    #[test]
    fn parses_status_and_summarizes_checks() {
        let checks = [
            PENDING.to_owned(),
            PASSED.replace("\"test\"", "\"build\""),
            FAILED.replace("\"test\"", "\"lint\""),
            CONTEXT_OK.to_owned(),
            r#"{"status":"COMPLETED","conclusion":"SKIPPED"}"#.to_owned(),
            r#"{"state":"ERROR"}"#.to_owned(),
            r#"{"status":"QUEUED"}"#.to_owned(),
        ]
        .join(",");
        let pull_request =
            PullRequest::parse(&pr_json("OPEN", "REVIEW_REQUIRED", &checks)).unwrap();
        assert_eq!(pull_request.number, 42);
        assert_eq!(pull_request.url, "https://github.com/acme/widgets/pull/42");
        assert_eq!(
            pull_request.checks,
            Checks {
                passed: 2,
                failed: 2,
                pending: 2,
                skipped: 1,
            }
        );
        assert_eq!(
            pull_request.status_line(),
            "open · mergeable (blocked) · review required · checks: 2 failed, 2 pending, 2 passed, 1 skipped"
        );
        assert_eq!(
            pull_request.updated.unwrap().to_rfc3339(),
            "2026-12-14T16:40:00+00:00"
        );
        assert!(PullRequest::parse("{}").is_err());
        assert!(PullRequest::parse("not json").is_err());
    }

    #[test]
    fn counts_only_the_newest_attempt_of_a_rerun_check() {
        let attempt = |conclusion: &str, started: &str| {
            format!(
                r#"{{"__typename":"CheckRun","name":"test","workflowName":"ci","status":"COMPLETED","conclusion":"{conclusion}","startedAt":"{started}"}}"#
            )
        };
        let rerun_passed = [
            attempt("SUCCESS", "2026-12-14T16:30:00Z"),
            attempt("FAILURE", "2026-12-14T16:10:00Z"),
            CONTEXT_OK.to_owned(),
        ]
        .join(",");
        let pull_request = PullRequest::parse(&pr_json("OPEN", "", &rerun_passed)).unwrap();
        assert_eq!(pull_request.checks.summary(), "2 passed");
        let rerun_queued = [
            attempt("FAILURE", "2026-12-14T16:10:00Z"),
            r#"{"__typename":"CheckRun","name":"test","workflowName":"ci","status":"QUEUED","conclusion":"","startedAt":null}"#.to_owned(),
        ]
        .join(",");
        let pull_request = PullRequest::parse(&pr_json("OPEN", "", &rerun_queued)).unwrap();
        assert_eq!(pull_request.checks.summary(), "1 pending");
        let skipped_without_time = [
            r#"{"__typename":"CheckRun","name":"test","workflowName":"ci","status":"COMPLETED","conclusion":"SKIPPED","startedAt":null}"#.to_owned(),
            attempt("FAILURE", "2026-12-14T16:10:00Z"),
        ]
        .join(",");
        let pull_request = PullRequest::parse(&pr_json("OPEN", "", &skipped_without_time)).unwrap();
        assert_eq!(pull_request.checks.summary(), "1 failed");
        let skipped_rerun = [
            attempt("FAILURE", "2026-12-14T16:10:00Z"),
            r#"{"__typename":"CheckRun","name":"test","workflowName":"ci","status":"COMPLETED","conclusion":"SKIPPED","startedAt":null,"completedAt":"2026-12-14T16:40:00Z"}"#.to_owned(),
        ]
        .join(",");
        let pull_request = PullRequest::parse(&pr_json("OPEN", "", &skipped_rerun)).unwrap();
        assert_eq!(pull_request.checks.summary(), "1 skipped");
        let zero_started = skipped_rerun.replace(
            r#""startedAt":null"#,
            r#""startedAt":"0001-01-01T00:00:00Z""#,
        );
        let pull_request = PullRequest::parse(&pr_json("OPEN", "", &zero_started)).unwrap();
        assert_eq!(pull_request.checks.summary(), "1 skipped");
    }

    #[test]
    fn classifies_gh_failures() {
        assert_eq!(
            classify_failure(
                "feature".into(),
                "no pull requests found for branch \"feature\"\n"
            ),
            Lookup::Missing {
                branch: "feature".into()
            }
        );
        assert_eq!(
            classify_failure(
                "feature".into(),
                "To get started with GitHub CLI, please run:  gh auth login"
            ),
            Lookup::Unavailable(Problem::Unauthenticated)
        );
        assert_eq!(
            classify_failure(
                "feature".into(),
                "none of the git remotes configured for this repository point to a known GitHub host"
            ),
            Lookup::Unavailable(Problem::NoRemote)
        );
        assert_eq!(
            classify_failure("feature".into(), "\nHTTP 502: Bad Gateway\nmore"),
            Lookup::Unavailable(Problem::Failed("HTTP 502: Bad Gateway".into()))
        );
    }

    #[test]
    fn status_view_lists_attention_checks_with_copyable_links() {
        let checks = [
            r#"{"__typename":"StatusContext","context":"ci","state":"PENDING","targetUrl":"https://ci.example/build/1"}"#.to_owned(),
            r#"{"__typename":"CheckRun","name":"lint","status":"COMPLETED","conclusion":"FAILURE","detailsUrl":"https://ci.example/lint/1"}"#.to_owned(),
            PASSED.to_owned(),
        ]
        .join(",");
        let pull_request = PullRequest::parse(&pr_json("OPEN", "APPROVED", &checks)).unwrap();
        assert_eq!(pull_request.check_details.len(), 3);
        assert_eq!(
            pull_request.checks.summary(),
            "1 failed, 1 pending, 1 passed"
        );
        let spec = status_view(
            Lookup::Found(Box::new(pull_request)),
            false,
            std::path::PathBuf::from("/tmp/repo"),
        )
        .unwrap();
        let Kind::List(items) = spec.kind else {
            panic!("expected a list");
        };
        let ci = items
            .iter()
            .find(|item| item.label == "Check: ci — pending")
            .expect("pending check row");
        assert_eq!(ci.value, "https://ci.example/build/1");
        let lint = items
            .iter()
            .find(|item| item.label == "Check: lint — failed")
            .expect("failed check row");
        assert_eq!(lint.value, "https://ci.example/lint/1");
        assert!(
            items
                .iter()
                .any(|item| item.label == "Check: test — passed")
        );
    }

    #[test]
    fn status_view_lists_details_and_degrades_to_notices() {
        let spec = status_view(
            found("OPEN", "REVIEW_REQUIRED", PASSED),
            true,
            std::path::PathBuf::from("/tmp/repo"),
        )
        .unwrap();
        assert_eq!(
            spec.purpose,
            Purpose::PullRequestStatus {
                cwd: std::path::PathBuf::from("/tmp/repo"),
                target: "https://github.com/acme/widgets/pull/42".into()
            }
        );
        let Kind::List(items) = spec.kind else {
            panic!("expected a list");
        };
        let labels: Vec<_> = items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "PR #42 Add watcher",
                "https://github.com/acme/widgets/pull/42",
                "State: open",
                "Mergeability: mergeable (blocked)",
                "Review: review required",
                "Checks: 1 passed",
                "Check: test — passed",
                "Updated: 2026-12-14 16:40 UTC",
                "Watch: on (/pr-watch off stops)",
                "Approve this pull request",
                "Merge this pull request",
                "Enable auto-merge",
            ]
        );
        assert_eq!(items[1].value, "https://github.com/acme/widgets/pull/42");

        let approved = status_view(
            found("OPEN", "APPROVED", PASSED),
            true,
            std::path::PathBuf::from("/tmp/repo"),
        )
        .unwrap();
        let Kind::List(approved_items) = approved.kind else {
            panic!("expected a list");
        };
        assert!(
            !approved_items
                .iter()
                .any(|item| item.value == ACTION_APPROVE)
        );
        assert!(approved_items.iter().any(|item| item.value == ACTION_MERGE));

        let auto_json = pr_json("OPEN", "APPROVED", PASSED).replace(
            "\"autoMergeRequest\":null",
            "\"autoMergeRequest\":{\"mergeMethod\":\"SQUASH\"}",
        );
        let auto = PullRequest::parse(&auto_json).unwrap();
        assert_eq!(auto.auto_merge_method.as_deref(), Some("SQUASH"));
        let auto = status_view(
            Lookup::Found(Box::new(auto)),
            true,
            std::path::PathBuf::from("/tmp/repo"),
        )
        .unwrap();
        let Kind::List(auto_items) = auto.kind else {
            panic!("expected a list");
        };
        let auto_labels: Vec<_> = auto_items.iter().map(|item| item.label.as_str()).collect();
        assert!(auto_labels.contains(&"Auto-merge: enabled (squash)"));
        assert!(
            auto_items
                .iter()
                .any(|item| item.value == ACTION_DISABLE_AUTO_MERGE)
        );
        assert!(
            !auto_items
                .iter()
                .any(|item| item.value == ACTION_MERGE || item.value == ACTION_AUTO_MERGE)
        );

        for state in ["CLEAN", "HAS_HOOKS", "UNSTABLE"] {
            let json = pr_json("OPEN", "APPROVED", PENDING).replace("BLOCKED", state);
            let immediate = status_view(
                Lookup::Found(Box::new(PullRequest::parse(&json).unwrap())),
                true,
                std::path::PathBuf::from("/tmp/repo"),
            )
            .unwrap();
            let Kind::List(immediate_items) = immediate.kind else {
                panic!("expected a list");
            };
            assert!(
                immediate_items
                    .iter()
                    .any(|item| item.value == ACTION_MERGE),
                "{state} should still allow an explicit immediate merge"
            );
            assert!(
                !immediate_items
                    .iter()
                    .any(|item| item.value == ACTION_AUTO_MERGE),
                "{state} would ignore --auto and merge immediately"
            );
        }

        let queued_json = pr_json("OPEN", "APPROVED", PASSED).replace(
            "\"autoMergeRequest\":null",
            "\"autoMergeRequest\":null,\"isInMergeQueue\":true",
        );
        let queued = status_view(
            Lookup::Found(Box::new(PullRequest::parse(&queued_json).unwrap())),
            true,
            std::path::PathBuf::from("/tmp/repo"),
        )
        .unwrap();
        let Kind::List(queued_items) = queued.kind else {
            panic!("expected a list");
        };
        let queued_labels: Vec<_> = queued_items
            .iter()
            .map(|item| item.label.as_str())
            .collect();
        assert!(queued_labels.contains(&"Auto-merge: queued in the merge queue"));
        assert!(!queued_items.iter().any(|item| {
            item.value == ACTION_MERGE
                || item.value == ACTION_AUTO_MERGE
                || item.value == ACTION_DISABLE_AUTO_MERGE
        }));

        let closed = status_view(
            found("CLOSED", "APPROVED", PASSED),
            true,
            std::path::PathBuf::from("/tmp/repo"),
        )
        .unwrap();
        let Kind::List(closed_items) = closed.kind else {
            panic!("expected a list");
        };
        assert!(
            !closed_items
                .iter()
                .any(|item| item.value == ACTION_APPROVE || item.value == ACTION_MERGE)
        );

        let missing = status_view(
            Lookup::Missing {
                branch: "feature".into(),
            },
            false,
            std::path::PathBuf::from("/tmp/repo"),
        )
        .unwrap_err();
        assert_eq!(missing.level, NoticeLevel::Info);
        assert!(missing.text.contains("No pull request for branch feature"));
        let missing_gh = status_view(
            Lookup::Unavailable(Problem::GhMissing),
            false,
            std::path::PathBuf::from("/tmp/repo"),
        )
        .unwrap_err();
        assert_eq!(missing_gh.level, NoticeLevel::Warning);
        assert!(missing_gh.text.contains("gh) is not installed"));
    }

    #[test]
    fn tracker_notifies_only_on_meaningful_transitions() {
        let interval = Duration::from_secs(120);
        let mut tracker = Tracker::default();

        let first = tracker.observe(found("OPEN", "REVIEW_REQUIRED", PENDING), interval);
        assert_eq!(first.next, Some(interval));
        let notice = first.notice.unwrap();
        assert_eq!(notice.level, NoticeLevel::Info);
        assert!(notice.text.starts_with("Watching PR #42 Add watcher: open"));

        let unchanged = tracker.observe(found("OPEN", "REVIEW_REQUIRED", PENDING), interval);
        assert_eq!(
            unchanged,
            Step {
                notice: None,
                next: Some(interval)
            }
        );

        let failed = tracker.observe(found("OPEN", "REVIEW_REQUIRED", FAILED), interval);
        let notice = failed.notice.unwrap();
        assert_eq!(notice.level, NoticeLevel::Warning);
        assert_eq!(
            notice.text,
            "PR #42 Add watcher: checks 1 pending → 1 failed."
        );

        let green = tracker.observe(found("OPEN", "APPROVED", PASSED), interval);
        let notice = green.notice.unwrap();
        assert_eq!(notice.level, NoticeLevel::Success);
        assert_eq!(
            notice.text,
            "PR #42 Add watcher: review review required → approved; checks 1 failed → 1 passed."
        );

        let merged = tracker.observe(found("MERGED", "APPROVED", PASSED), interval);
        assert_eq!(merged.next, None);
        let notice = merged.notice.unwrap();
        assert_eq!(notice.level, NoticeLevel::Success);
        assert_eq!(
            notice.text,
            "PR #42 Add watcher: open → merged; stopped watching."
        );
    }

    #[test]
    fn tracker_ignores_unknown_mergeability_and_reports_conflicts() {
        let interval = Duration::from_secs(120);
        let mut tracker = Tracker::default();
        tracker.observe(found("OPEN", "", PASSED), interval);
        let unknown = pr_json("OPEN", "", PASSED).replace("\"MERGEABLE\"", "\"UNKNOWN\"");
        let step = tracker.observe(
            Lookup::Found(Box::new(PullRequest::parse(&unknown).unwrap())),
            interval,
        );
        assert_eq!(step.notice, None);
        let conflicting = pr_json("OPEN", "", PASSED).replace("\"MERGEABLE\"", "\"CONFLICTING\"");
        let step = tracker.observe(
            Lookup::Found(Box::new(PullRequest::parse(&conflicting).unwrap())),
            interval,
        );
        let notice = step.notice.unwrap();
        assert_eq!(notice.level, NoticeLevel::Warning);
        assert!(
            notice
                .text
                .contains("mergeable (blocked) → has conflicts (blocked)")
        );
    }

    #[test]
    fn tracker_reports_conflicts_found_after_unknown_mergeability() {
        let interval = Duration::from_secs(120);
        let mut tracker = Tracker::default();
        let unknown = pr_json("OPEN", "", PASSED).replace("\"MERGEABLE\"", "\"UNKNOWN\"");
        tracker.observe(
            Lookup::Found(Box::new(PullRequest::parse(&unknown).unwrap())),
            interval,
        );
        let mergeable = pr_json("OPEN", "", PASSED);
        let step = tracker.observe(
            Lookup::Found(Box::new(PullRequest::parse(&mergeable).unwrap())),
            interval,
        );
        assert_eq!(step.notice, None);
        let mut tracker = Tracker::default();
        tracker.observe(
            Lookup::Found(Box::new(PullRequest::parse(&unknown).unwrap())),
            interval,
        );
        let conflicting = pr_json("OPEN", "", PASSED).replace("\"MERGEABLE\"", "\"CONFLICTING\"");
        let notice = tracker
            .observe(
                Lookup::Found(Box::new(PullRequest::parse(&conflicting).unwrap())),
                interval,
            )
            .notice
            .unwrap();
        assert_eq!(notice.level, NoticeLevel::Warning);
        assert!(notice.text.contains("→ has conflicts"), "{}", notice.text);
    }

    #[test]
    fn tracker_reports_checks_that_appear_already_green() {
        let interval = Duration::from_secs(120);
        let mut tracker = Tracker::default();
        tracker.observe(found("OPEN", "", ""), interval);
        let notice = tracker
            .observe(found("OPEN", "", PASSED), interval)
            .notice
            .unwrap();
        assert_eq!(notice.level, NoticeLevel::Success);
        assert_eq!(
            notice.text,
            "PR #42 Add watcher: checks no checks → 1 passed."
        );
    }

    #[test]
    fn tracker_stays_quiet_while_pending_checks_progress() {
        let interval = Duration::from_secs(120);
        let mut tracker = Tracker::default();
        let lint_pending = PENDING.replace("\"test\"", "\"lint\"");
        let lint_passed = PASSED.replace("\"test\"", "\"lint\"");
        tracker.observe(
            found("OPEN", "", &[PENDING, lint_pending.as_str()].join(",")),
            interval,
        );
        let step = tracker.observe(
            found("OPEN", "", &[PENDING, lint_passed.as_str()].join(",")),
            interval,
        );
        assert_eq!(step.notice, None);
        let notice = tracker
            .observe(
                found("OPEN", "", &[PASSED, lint_passed.as_str()].join(",")),
                interval,
            )
            .notice
            .unwrap();
        assert_eq!(notice.level, NoticeLevel::Success);
        assert_eq!(
            notice.text,
            "PR #42 Add watcher: checks 1 pending, 1 passed → 2 passed."
        );
    }

    #[test]
    fn tracker_announces_when_the_branch_links_another_pull_request() {
        let interval = Duration::from_secs(120);
        let mut tracker = Tracker::default();
        tracker.observe(found("OPEN", "", PASSED), interval);
        let other = pr_json("OPEN", "", PASSED)
            .replace("\"number\":42", "\"number\":43")
            .replace("pull/42", "pull/43");
        let step = tracker.observe(
            Lookup::Found(Box::new(PullRequest::parse(&other).unwrap())),
            interval,
        );
        assert_eq!(step.next, Some(interval));
        assert_eq!(
            step.notice.unwrap().text,
            "Branch now links PR #43 Add watcher instead of PR #42: open · mergeable (blocked) · no review decision · checks: 1 passed."
        );
        let step = tracker.observe(
            Lookup::Found(Box::new(PullRequest::parse(&other).unwrap())),
            interval,
        );
        assert_eq!(step.notice, None);
    }

    #[test]
    fn tracker_reports_failures_once_backs_off_and_stops_on_removal() {
        let interval = Duration::from_secs(120);
        let mut tracker = Tracker::default();
        tracker.observe(found("OPEN", "", PENDING), interval);

        let transient = || Lookup::Unavailable(Problem::Failed("HTTP 502".into()));
        let first = tracker.observe(transient(), interval);
        assert_eq!(first.next, Some(interval * 2));
        assert!(
            first
                .notice
                .unwrap()
                .text
                .contains("HTTP 502; retrying quietly")
        );
        let second = tracker.observe(transient(), interval);
        assert_eq!(second.notice, None);
        assert_eq!(second.next, Some(interval * 4));
        let capped = tracker.observe(transient(), interval);
        assert_eq!(capped.next, Some(MAX_RETRY_DELAY));

        let recovered = tracker.observe(found("OPEN", "", PENDING), interval);
        assert!(
            recovered
                .notice
                .unwrap()
                .text
                .starts_with("Pull request watch recovered")
        );
        assert_eq!(recovered.next, Some(interval));

        let removed = tracker.observe(
            Lookup::Missing {
                branch: "feature".into(),
            },
            interval,
        );
        assert_eq!(removed.next, None);
        assert_eq!(
            removed.notice.unwrap().text,
            "PR #42 is no longer linked to branch feature; stopped watching."
        );

        let mut tracker = Tracker::default();
        let unauthenticated =
            tracker.observe(Lookup::Unavailable(Problem::Unauthenticated), interval);
        assert_eq!(unauthenticated.next, None);
        assert!(
            unauthenticated
                .notice
                .unwrap()
                .text
                .contains("gh auth login")
        );

        let mut tracker = Tracker::default();
        for _ in 1..MAX_CONSECUTIVE_FAILURES {
            assert!(tracker.observe(transient(), interval).next.is_some());
        }
        let gave_up = tracker.observe(transient(), interval);
        assert_eq!(gave_up.next, None);
        assert!(
            gave_up
                .notice
                .unwrap()
                .text
                .contains("after 8 failed checks")
        );
    }

    #[cfg(unix)]
    mod fake_gh {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        struct Fixture {
            dir: tempfile::TempDir,
            repo: PathBuf,
            gh: PathBuf,
        }

        impl Fixture {
            fn new(remote: bool) -> Self {
                let dir = tempfile::tempdir().unwrap();
                let repo = dir.path().join("repo");
                std::fs::create_dir(&repo).unwrap();
                git(&repo, &["init", "-q"]);
                git(&repo, &["symbolic-ref", "HEAD", "refs/heads/feature"]);
                if remote {
                    git(
                        &repo,
                        &[
                            "remote",
                            "add",
                            "origin",
                            "https://github.com/acme/widgets.git",
                        ],
                    );
                }
                let gh = dir.path().join("gh");
                let state = dir.path().display().to_string();
                std::fs::write(
                    &gh,
                    format!(
                        r#"#!/bin/sh
state='{state}'
printf '%s\n' "$*" >> "$state/args"
n=$(cat "$state/count" 2>/dev/null || echo 0)
n=$((n + 1))
echo "$n" > "$state/count"
if [ -f "$state/sleep" ]; then sleep 5; fi
if [ -f "$state/reject-auto" ]; then
  case "$*" in
    *autoMergeRequest*) echo 'Unknown JSON field: "autoMergeRequest"' >&2; exit 1;;
  esac
fi
if [ -f "$state/reject-queue" ]; then
  case "$*" in
    *isInMergeQueue*) echo 'Unknown JSON field: "isInMergeQueue"' >&2; exit 1;;
  esac
fi
reply="$state/reply-$n"
if [ ! -e "$reply.out" ] && [ ! -e "$reply.err" ]; then reply="$state/reply"; fi
if [ -e "$reply.err" ]; then cat "$reply.err" >&2; exit 1; fi
cat "$reply.out"
"#
                    ),
                )
                .unwrap();
                std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
                Self { dir, repo, gh }
            }

            fn reply(&self, call: Option<usize>, result: Result<&str, &str>) {
                let name = call.map_or_else(|| "reply".to_owned(), |call| format!("reply-{call}"));
                let (extension, body) = match result {
                    Ok(body) => ("out", body),
                    Err(body) => ("err", body),
                };
                std::fs::write(self.dir.path().join(format!("{name}.{extension}")), body).unwrap();
            }

            fn calls(&self) -> Vec<String> {
                std::fs::read_to_string(self.dir.path().join("args"))
                    .unwrap_or_default()
                    .lines()
                    .map(str::to_owned)
                    .collect()
            }

            fn client(&self) -> Client {
                Client::new(self.gh.clone())
            }
        }

        fn git(cwd: &Path, args: &[&str]) {
            let status = hl_engine::process::git_command()
                .current_dir(cwd)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        }

        #[tokio::test]
        async fn lookup_reads_the_branch_pull_request() {
            let fixture = Fixture::new(true);
            let failing = r#"{"__typename":"CheckRun","name":"lint","status":"COMPLETED","conclusion":"FAILURE","detailsUrl":"https://ci.example/lint/1"}"#;
            fixture.reply(None, Ok(&pr_json("OPEN", "APPROVED", failing)));
            let Lookup::Found(pull_request) = fixture.client().lookup(&fixture.repo).await else {
                panic!("expected a pull request");
            };
            assert_eq!(pull_request.number, 42);
            assert_eq!(pull_request.review_label(), "approved");
            let spec =
                status_view(Lookup::Found(pull_request), false, fixture.repo.clone()).unwrap();
            let Kind::List(items) = spec.kind else {
                panic!("expected a list");
            };
            let check = items
                .iter()
                .find(|item| item.label == "Check: lint — failed")
                .expect("failed check row");
            assert_eq!(check.value, "https://ci.example/lint/1");
            assert_eq!(fixture.calls(), [format!("pr view --json {FIELDS}")]);
        }

        #[tokio::test]
        async fn lookup_retries_without_extended_fields_for_older_gh() {
            let fixture = Fixture::new(true);
            std::fs::write(fixture.dir.path().join("reject-auto"), "").unwrap();
            fixture.reply(None, Ok(&pr_json("OPEN", "APPROVED", PASSED)));
            let Lookup::Found(pull_request) = fixture.client().lookup(&fixture.repo).await else {
                panic!("expected a pull request");
            };
            assert_eq!(pull_request.number, 42);
            assert_eq!(pull_request.auto_merge_method, None);
            assert!(!pull_request.in_merge_queue);
            assert_eq!(
                fixture.calls(),
                [
                    format!("pr view --json {FIELDS}"),
                    format!("pr view --json {BASE_FIELDS}")
                ]
            );
        }

        #[tokio::test]
        async fn lookup_preserves_auto_merge_when_only_queue_fields_are_unsupported() {
            let fixture = Fixture::new(true);
            std::fs::write(fixture.dir.path().join("reject-queue"), "").unwrap();
            let json = pr_json("OPEN", "APPROVED", PASSED).replace(
                "\"autoMergeRequest\":null",
                "\"autoMergeRequest\":{\"mergeMethod\":\"SQUASH\"}",
            );
            fixture.reply(None, Ok(&json));
            let Lookup::Found(pull_request) = fixture.client().lookup(&fixture.repo).await else {
                panic!("expected a pull request");
            };
            assert_eq!(pull_request.auto_merge_method.as_deref(), Some("SQUASH"));
            assert!(!pull_request.in_merge_queue);
            assert_eq!(
                fixture.calls(),
                [
                    format!("pr view --json {FIELDS}"),
                    format!("pr view --json {AUTO_MERGE_FIELDS}")
                ]
            );
        }

        #[tokio::test]
        async fn lookup_reports_missing_pull_requests_and_gh_errors() {
            let fixture = Fixture::new(true);
            fixture.reply(
                Some(1),
                Err("no pull requests found for branch \"feature\""),
            );
            fixture.reply(
                Some(2),
                Err("You are not logged into any GitHub hosts. To log in, run: gh auth login"),
            );
            fixture.reply(Some(3), Ok("{\"title\":"));
            let client = fixture.client();
            assert_eq!(
                client.lookup(&fixture.repo).await,
                Lookup::Missing {
                    branch: "feature".into()
                }
            );
            assert_eq!(
                client.lookup(&fixture.repo).await,
                Lookup::Unavailable(Problem::Unauthenticated)
            );
            assert!(matches!(
                client.lookup(&fixture.repo).await,
                Lookup::Unavailable(Problem::Failed(message)) if message.contains("unreadable")
            ));
        }

        #[tokio::test]
        async fn lookup_degrades_without_gh_remote_branch_or_answer() {
            let fixture = Fixture::new(false);
            assert_eq!(
                fixture.client().lookup(&fixture.repo).await,
                Lookup::Unavailable(Problem::NoRemote)
            );
            assert!(
                fixture.calls().is_empty(),
                "gh must not run without a remote"
            );

            let fixture = Fixture::new(true);
            let missing = Client::new(fixture.dir.path().join("no-such-gh"));
            assert_eq!(
                missing.lookup(&fixture.repo).await,
                Lookup::Unavailable(Problem::GhMissing)
            );

            let not_repo = fixture.dir.path().join("plain");
            std::fs::create_dir(&not_repo).unwrap();
            assert_eq!(
                fixture.client().lookup(&not_repo).await,
                Lookup::Unavailable(Problem::NotRepository)
            );

            let gone = fixture.dir.path().join("gone");
            assert_eq!(
                fixture.client().lookup(&gone).await,
                Lookup::Unavailable(Problem::MissingDirectory(gone.clone()))
            );
            assert!(!Problem::MissingDirectory(gone).transient());

            std::fs::write(fixture.dir.path().join("sleep"), "").unwrap();
            let slow = fixture.client().with_timeout(Duration::from_millis(300));
            assert_eq!(
                slow.lookup(&fixture.repo).await,
                Lookup::Unavailable(Problem::TimedOut)
            );
        }

        #[tokio::test]
        async fn watch_follows_check_transitions_until_merged() {
            let fixture = Fixture::new(true);
            fixture.reply(Some(1), Ok(&pr_json("OPEN", "REVIEW_REQUIRED", PENDING)));
            fixture.reply(Some(2), Ok(&pr_json("OPEN", "REVIEW_REQUIRED", PENDING)));
            fixture.reply(Some(3), Err("HTTP 502: Bad Gateway"));
            fixture.reply(Some(4), Err("HTTP 502: Bad Gateway"));
            fixture.reply(Some(5), Ok(&pr_json("OPEN", "REVIEW_REQUIRED", FAILED)));
            fixture.reply(Some(6), Ok(&pr_json("OPEN", "APPROVED", PASSED)));
            fixture.reply(None, Ok(&pr_json("MERGED", "APPROVED", PASSED)));
            let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
            let mut watches = Watches::default();
            let session = SessionId::from_u128(0x9e);
            assert!(watches.start(
                session,
                fixture.repo.clone(),
                fixture.client(),
                Duration::from_millis(5),
                move |notice| {
                    let _ = sender.send(notice);
                },
            ));
            let mut notices = Vec::new();
            while let Some(notice) = tokio::time::timeout(Duration::from_secs(20), receiver.recv())
                .await
                .unwrap()
            {
                notices.push((notice.level, notice.text));
            }
            assert_eq!(
                notices,
                [
                    (
                        NoticeLevel::Info,
                        "Watching PR #42 Add watcher: open · mergeable (blocked) · review required · checks: 1 pending.".to_owned()
                    ),
                    (
                        NoticeLevel::Warning,
                        "Pull request watch could not refresh: HTTP 502: Bad Gateway; retrying quietly.".to_owned()
                    ),
                    (
                        NoticeLevel::Warning,
                        "PR #42 Add watcher: checks 1 pending → 1 failed.".to_owned()
                    ),
                    (
                        NoticeLevel::Success,
                        "PR #42 Add watcher: review review required → approved; checks 1 failed → 1 passed.".to_owned()
                    ),
                    (
                        NoticeLevel::Success,
                        "PR #42 Add watcher: open → merged; stopped watching.".to_owned()
                    ),
                ]
            );
            assert_eq!(fixture.calls().len(), 7);
            assert!(!watches.is_watching(session));
        }

        #[tokio::test]
        async fn watching_another_directory_replaces_the_old_watch() {
            let first = Fixture::new(true);
            first.reply(None, Ok(&pr_json("OPEN", "", PENDING)));
            let second = Fixture::new(true);
            second.reply(None, Ok(&pr_json("OPEN", "", PASSED)));
            let mut watches = Watches::default();
            let session = SessionId::from_u128(0x9e);
            let interval = Duration::from_millis(20);
            assert!(watches.start(
                session,
                first.repo.clone(),
                first.client(),
                interval,
                |_| {}
            ));
            assert!(watches.start(
                session,
                second.repo.clone(),
                second.client(),
                interval,
                |_| {}
            ));
            assert!(watches.is_watching_dir(session, &second.repo));
            assert!(!watches.is_watching_dir(session, &first.repo));
            tokio::time::sleep(interval * 3).await;
            let calls = first.calls().len();
            tokio::time::sleep(interval * 5).await;
            assert_eq!(first.calls().len(), calls);
            assert!(!second.calls().is_empty());
        }

        #[tokio::test]
        async fn renaming_a_watch_keeps_one_task_under_the_new_session() {
            let fixture = Fixture::new(true);
            fixture.reply(None, Ok(&pr_json("OPEN", "", PENDING)));
            let mut watches = Watches::default();
            let old = SessionId::from_u128(0x9e);
            let new = SessionId::from_u128(0x9f);
            let interval = Duration::from_millis(20);
            assert!(watches.start(
                old,
                fixture.repo.clone(),
                fixture.client(),
                interval,
                |_| {}
            ));
            watches.rename(old, new);
            assert!(!watches.is_watching(old));
            assert!(watches.is_watching_dir(new, &fixture.repo));
            assert!(watches.stop(new));
            tokio::time::sleep(interval * 2).await;
            let calls = fixture.calls().len();
            tokio::time::sleep(interval * 5).await;
            assert_eq!(fixture.calls().len(), calls);
        }

        #[tokio::test]
        async fn stopping_a_watch_cancels_polling() {
            let fixture = Fixture::new(true);
            fixture.reply(None, Ok(&pr_json("OPEN", "", PENDING)));
            let mut watches = Watches::default();
            let session = SessionId::from_u128(0x9e);
            let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
            let interval = Duration::from_millis(20);
            assert!(watches.start(
                session,
                fixture.repo.clone(),
                fixture.client(),
                interval,
                move |notice| {
                    let _ = sender.send(notice);
                },
            ));
            assert!(!watches.start(
                session,
                fixture.repo.clone(),
                fixture.client(),
                interval,
                |_| {},
            ));
            receiver.recv().await.unwrap();
            assert!(watches.stop(session));
            assert!(!watches.stop(session));
            let calls = fixture.calls().len();
            tokio::time::sleep(interval * 10).await;
            assert_eq!(fixture.calls().len(), calls);
            assert!(receiver.recv().await.is_none());
        }
    }
}

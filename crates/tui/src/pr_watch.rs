use chrono::{DateTime, Utc};
use eyre::{Result, bail, eyre};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub const DEFAULT_POLL_INTERVAL_SECS: u64 = 60;
pub const DEFAULT_MAX_COMMENT_WAKEUPS: u32 = 3;
pub const DEFAULT_MAX_ERRORS: u32 = 3;
const GH_TIMEOUT_SECS: u64 = 30;
const COMMENT_SNIPPET_CHARS: usize = 240;

pub fn parse_poll_interval(value: &str) -> Result<Duration> {
    let trimmed = value.trim();
    let (number, scale_ms) = if let Some(v) = trimmed.strip_suffix("ms") {
        (v, 1.0)
    } else if let Some(v) = trimmed.strip_suffix('s') {
        (v, 1_000.0)
    } else if let Some(v) = trimmed.strip_suffix('m') {
        (v, 60_000.0)
    } else if let Some(v) = trimmed.strip_suffix('h') {
        (v, 3_600_000.0)
    } else if let Some(v) = trimmed.strip_suffix('d') {
        (v, 86_400_000.0)
    } else {
        (trimmed, 1_000.0)
    };
    let ms = number
        .parse::<f64>()
        .map_err(|_| eyre!("invalid poll interval: {value}"))?
        * scale_ms;
    if !ms.is_finite() || ms <= 0.0 {
        bail!("poll interval must be greater than zero: {value}");
    }
    Ok(Duration::from_millis(ms.ceil() as u64))
}

const GH_PR_VIEW_FIELDS: &str = "number,url,title,state,mergeable,mergeStateStatus,headRefOid,statusCheckRollup,reviews,comments";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchConfig {
    pub max_comment_wakeups: u32,
    pub max_errors: u32,
}

impl Default for WatchConfig {
    fn default() -> Self {
        Self {
            max_comment_wakeups: DEFAULT_MAX_COMMENT_WAKEUPS,
            max_errors: DEFAULT_MAX_ERRORS,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrLifecycleState {
    Open,
    Merged,
    Closed,
    Unknown(String),
}

impl PrLifecycleState {
    fn from_gh(value: &str) -> Self {
        match value.trim().to_ascii_uppercase().as_str() {
            "OPEN" => Self::Open,
            "MERGED" => Self::Merged,
            "CLOSED" => Self::Closed,
            other => Self::Unknown(other.to_owned()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    Passed,
    Failed(String),
    Pending,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckSummary {
    pub name: String,
    pub outcome: CheckOutcome,
    pub is_required: bool,
    pub url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewCommentItem {
    pub id: String,
    pub kind: String,
    pub author: String,
    pub state: Option<String>,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrSnapshot {
    pub number: u64,
    pub required_checks_known: bool,
    pub url: String,
    pub title: String,
    pub state: PrLifecycleState,
    pub mergeable: Option<String>,
    pub merge_state_status: Option<String>,
    pub head_sha: String,
    pub checks: Vec<CheckSummary>,
    pub reviews: Vec<ReviewCommentItem>,
    pub comments: Vec<ReviewCommentItem>,
}

impl PrSnapshot {
    pub fn is_conflicting(&self) -> bool {
        self.mergeable
            .as_deref()
            .is_some_and(|v| v.eq_ignore_ascii_case("CONFLICTING"))
            || self
                .merge_state_status
                .as_deref()
                .is_some_and(|v| v.eq_ignore_ascii_case("DIRTY"))
    }

    pub fn is_definitely_mergeable(&self) -> bool {
        self.mergeable
            .as_deref()
            .is_some_and(|v| v.eq_ignore_ascii_case("MERGEABLE"))
            && !self
                .merge_state_status
                .as_deref()
                .is_some_and(|v| v.eq_ignore_ascii_case("DIRTY"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PrEvent {
    ChecksFailed { checks: Vec<FailedCheck> },
    RequiredChecksPassed { count: usize, required_only: bool },
    NewReviewComments { items: Vec<ReviewCommentItem> },
    MergeConflict,
    Merged,
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedCheck {
    pub name: String,
    pub reason: String,
    pub url: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    Merged,
    Closed,
    RepeatedErrors,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PrWatchState {
    pub url: String,
    pub number: u64,
    pub title: String,
    #[serde(default)]
    pub initialized: bool,
    #[serde(default)]
    pub head_sha: String,
    #[serde(default)]
    pub reported_failed_checks: BTreeMap<String, String>,
    #[serde(default)]
    pub reported_required_checks_passed: bool,
    #[serde(default)]
    pub reported_conflict: bool,
    #[serde(default)]
    pub seen_review_ids: BTreeSet<String>,
    #[serde(default)]
    pub seen_comment_ids: BTreeSet<String>,
    #[serde(default)]
    pub consecutive_comment_only_wakeups: u32,
    #[serde(default)]
    pub comment_wakeups_suppressed: bool,
    #[serde(default)]
    pub stopped_reason: Option<StopReason>,
    #[serde(default)]
    pub last_polled_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PrWatchStore {
    #[serde(default)]
    pub watches: BTreeMap<String, PrWatchState>,
}

pub fn watch_key(url: &str, scope: &str) -> String {
    format!("{url}#{scope}")
}

impl PrWatchStore {
    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join("pr-watch.json")
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => return Err(error.into()),
        };
        serde_json::from_str(&text).map_err(|error| eyre!("invalid pr-watch state: {error}"))
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(self)?;
        static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
        let unique = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("json.{}.{unique}.tmp", std::process::id()));
        write_private(&tmp, text.as_bytes())?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }
}

fn path_with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(suffix);
    PathBuf::from(value)
}

struct PrWatchStoreLock {
    path: PathBuf,
}

impl PrWatchStoreLock {
    fn acquire(store_path: &Path) -> Result<Self> {
        let path = path_with_suffix(store_path, ".lock");
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        for _ in 0..200 {
            match std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)
            {
                Ok(mut file) => {
                    use std::io::Write as _;
                    let _ = writeln!(file, "{}", std::process::id());
                    return Ok(Self { path });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = std::fs::metadata(&path)
                        .and_then(|metadata| metadata.modified())
                        .ok()
                        .and_then(|modified| modified.elapsed().ok())
                        .is_some_and(|age| age > Duration::from_secs(30));
                    if stale {
                        let _ = std::fs::remove_file(&path);
                    } else {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
        bail!("timed out waiting for PR watch state lock")
    }
}

impl Drop for PrWatchStoreLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl PrWatchStore {
    pub fn load_recovering(path: &Path) -> Result<(Self, Option<String>)> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok((Self::default(), None));
            }
            Err(error) => return Err(error.into()),
        };
        match serde_json::from_str(&text) {
            Ok(store) => Ok((store, None)),
            Err(error) => {
                let backup =
                    path_with_suffix(path, &format!(".corrupt.{}", Utc::now().timestamp_millis()));
                if let Err(rename_error) = std::fs::rename(path, &backup) {
                    return Err(eyre!(
                        "invalid pr-watch state: {error}; could not preserve corrupt file: {rename_error}"
                    ));
                }
                Ok((
                    Self::default(),
                    Some(format!(
                        "PR watch state was corrupt and was moved to {}.",
                        backup.display()
                    )),
                ))
            }
        }
    }

    pub fn update_recovering<T>(
        path: &Path,
        update: impl FnOnce(&mut Self) -> T,
    ) -> Result<(T, Option<String>)> {
        let _lock = PrWatchStoreLock::acquire(path)?;
        let (mut store, warning) = Self::load_recovering(path)?;
        let result = update(&mut store);
        store.save(path)?;
        Ok((result, warning))
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        use std::os::unix::fs::PermissionsExt as _;
        let mut options = std::fs::OpenOptions::new();
        options.create(true).truncate(true).write(true).mode(0o600);
        std::io::Write::write_all(&mut options.open(path)?, bytes)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    std::fs::write(path, bytes)?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PollDecision {
    pub initialized_now: bool,
    pub events: Vec<PrEvent>,
    pub should_wake: bool,
    pub stop: Option<StopReason>,
    pub notice: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErrorDecision {
    pub consecutive_errors: u32,
    pub stop: bool,
    pub notice: String,
}

pub fn evaluate_poll(
    state: &mut PrWatchState,
    snapshot: &PrSnapshot,
    config: &WatchConfig,
    now: DateTime<Utc>,
) -> PollDecision {
    state.url = snapshot.url.clone();
    state.number = snapshot.number;
    state.title = snapshot.title.clone();
    state.last_polled_at = Some(now);

    match snapshot.state {
        PrLifecycleState::Merged => {
            if state.stopped_reason == Some(StopReason::Merged) {
                return PollDecision {
                    initialized_now: false,
                    events: Vec::new(),
                    should_wake: false,
                    stop: Some(StopReason::Merged),
                    notice: None,
                };
            }
            state.initialized = true;
            state.stopped_reason = Some(StopReason::Merged);
            return PollDecision {
                initialized_now: false,
                events: vec![PrEvent::Merged],
                should_wake: true,
                stop: Some(StopReason::Merged),
                notice: Some(format!(
                    "PR #{} merged; stopping PR watch.",
                    snapshot.number
                )),
            };
        }
        PrLifecycleState::Closed => {
            if state.stopped_reason == Some(StopReason::Closed) {
                return PollDecision {
                    initialized_now: false,
                    events: Vec::new(),
                    should_wake: false,
                    stop: Some(StopReason::Closed),
                    notice: None,
                };
            }
            state.initialized = true;
            state.stopped_reason = Some(StopReason::Closed);
            return PollDecision {
                initialized_now: false,
                events: vec![PrEvent::Closed],
                should_wake: true,
                stop: Some(StopReason::Closed),
                notice: Some(format!(
                    "PR #{} closed; stopping PR watch.",
                    snapshot.number
                )),
            };
        }
        PrLifecycleState::Open | PrLifecycleState::Unknown(_) => {
            if state.stopped_reason.is_some() {
                state.stopped_reason = None;
            }
        }
    }

    if !state.initialized {
        state.initialized = true;
        state.head_sha = snapshot.head_sha.clone();
        state.reported_failed_checks = current_failed_checks(&snapshot.checks);
        let (all_passed, _) =
            required_checks_passed(&snapshot.checks, snapshot.required_checks_known);
        state.reported_required_checks_passed = all_passed;
        state.reported_conflict = snapshot.is_conflicting();
        for review in &snapshot.reviews {
            state.seen_review_ids.insert(review.id.clone());
        }
        for comment in &snapshot.comments {
            state.seen_comment_ids.insert(comment.id.clone());
        }
        return PollDecision {
            initialized_now: true,
            events: Vec::new(),
            should_wake: false,
            stop: None,
            notice: Some(format!(
                "Watching PR #{}: {}",
                snapshot.number, snapshot.title
            )),
        };
    }

    if !snapshot.head_sha.is_empty() && snapshot.head_sha != state.head_sha {
        state.head_sha = snapshot.head_sha.clone();
        state.reported_failed_checks.clear();
        state.reported_required_checks_passed = false;
        state.reported_conflict = false;
        state.consecutive_comment_only_wakeups = 0;
        state.comment_wakeups_suppressed = false;
    }

    let mut events = Vec::new();

    let current_failed = current_failed_checks(&snapshot.checks);
    let newly_failed = snapshot
        .checks
        .iter()
        .filter_map(|check| match &check.outcome {
            CheckOutcome::Failed(reason)
                if state.reported_failed_checks.get(&check.name) != Some(reason) =>
            {
                Some(FailedCheck {
                    name: check.name.clone(),
                    reason: reason.clone(),
                    url: check.url.clone(),
                })
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    state.reported_failed_checks = current_failed;
    if !newly_failed.is_empty() {
        events.push(PrEvent::ChecksFailed {
            checks: newly_failed,
        });
    }

    let (all_passed, required_only) =
        required_checks_passed(&snapshot.checks, snapshot.required_checks_known);
    if all_passed {
        if !state.reported_required_checks_passed {
            state.reported_required_checks_passed = true;
            let count = if required_only {
                snapshot.checks.iter().filter(|c| c.is_required).count()
            } else {
                snapshot.checks.len()
            };
            events.push(PrEvent::RequiredChecksPassed {
                count,
                required_only,
            });
        }
    } else {
        state.reported_required_checks_passed = false;
    }

    if snapshot.is_conflicting() {
        if !state.reported_conflict {
            state.reported_conflict = true;
            events.push(PrEvent::MergeConflict);
        }
    } else if snapshot.is_definitely_mergeable() {
        state.reported_conflict = false;
    }

    let mut new_feedback = Vec::new();
    for review in &snapshot.reviews {
        if state.seen_review_ids.insert(review.id.clone()) {
            new_feedback.push(review.clone());
        }
    }
    for comment in &snapshot.comments {
        if state.seen_comment_ids.insert(comment.id.clone()) {
            new_feedback.push(comment.clone());
        }
    }
    if !new_feedback.is_empty() {
        events.push(PrEvent::NewReviewComments {
            items: new_feedback,
        });
    }

    if events.is_empty() {
        return PollDecision {
            initialized_now: false,
            events,
            should_wake: false,
            stop: None,
            notice: None,
        };
    }

    let comment_only = events
        .iter()
        .all(|event| matches!(event, PrEvent::NewReviewComments { .. }));
    if comment_only {
        if state.consecutive_comment_only_wakeups >= config.max_comment_wakeups {
            let notice = if !state.comment_wakeups_suppressed {
                state.comment_wakeups_suppressed = true;
                Some(format!(
                    "PR #{}: reached {} consecutive comment-only wakeups; suppressing further comment-only wakeups until a new push or CI/merge change.",
                    snapshot.number, config.max_comment_wakeups
                ))
            } else {
                None
            };
            return PollDecision {
                initialized_now: false,
                events,
                should_wake: false,
                stop: None,
                notice,
            };
        }
        state.consecutive_comment_only_wakeups += 1;
    } else {
        state.consecutive_comment_only_wakeups = 0;
        state.comment_wakeups_suppressed = false;
    }

    PollDecision {
        initialized_now: false,
        events,
        should_wake: true,
        stop: None,
        notice: None,
    }
}

pub fn record_read_error(
    consecutive_errors: &mut u32,
    error: &str,
    config: &WatchConfig,
) -> ErrorDecision {
    *consecutive_errors = consecutive_errors.saturating_add(1);
    let stop = *consecutive_errors >= config.max_errors;
    let notice = if stop {
        format!(
            "PR watch stopped after {} consecutive gh read errors: {error}",
            *consecutive_errors
        )
    } else {
        format!(
            "PR watch read error ({}/{}): {error}",
            *consecutive_errors, config.max_errors
        )
    };
    ErrorDecision {
        consecutive_errors: *consecutive_errors,
        stop,
        notice,
    }
}

fn current_failed_checks(checks: &[CheckSummary]) -> BTreeMap<String, String> {
    let mut failed = BTreeMap::new();
    for check in checks {
        if let CheckOutcome::Failed(reason) = &check.outcome {
            failed.insert(check.name.clone(), reason.clone());
        }
    }
    failed
}

fn required_checks_passed(checks: &[CheckSummary], required_known: bool) -> (bool, bool) {
    let required_only = checks.iter().any(|check| check.is_required);
    if required_known && !required_only {
        return (false, true);
    }
    let mut count = 0usize;
    for check in checks {
        if required_only && !check.is_required {
            continue;
        }
        count += 1;
        if !matches!(check.outcome, CheckOutcome::Passed) {
            return (false, required_only);
        }
    }
    (count > 0, required_only)
}

pub fn format_wakeup_prompt(
    snapshot: &PrSnapshot,
    events: &[PrEvent],
    custom_prefix: Option<&str>,
) -> String {
    let mut lines = Vec::new();
    if let Some(prefix) = custom_prefix.map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(prefix.to_owned());
        lines.push(String::new());
    }
    lines.push(format!(
        "PR watch update for #{} ({}) [{}]:",
        snapshot.number,
        prompt_safe(&snapshot.title),
        prompt_safe(&snapshot.url)
    ));
    if !snapshot.head_sha.is_empty() {
        let short_sha: String = snapshot.head_sha.chars().take(12).collect();
        lines.push(format!("Head commit: {short_sha}"));
    }
    for event in events {
        match event {
            PrEvent::ChecksFailed { checks } => {
                lines.push("Failed checks:".into());
                for check in checks {
                    match &check.url {
                        Some(url) if !url.is_empty() => {
                            lines.push(format!(
                                "- {} ({}) {}",
                                prompt_safe(&check.name),
                                prompt_safe(&check.reason),
                                prompt_safe(url)
                            ));
                        }
                        _ => lines.push(format!(
                            "- {} ({})",
                            prompt_safe(&check.name),
                            prompt_safe(&check.reason)
                        )),
                    }
                }
            }
            PrEvent::RequiredChecksPassed {
                count,
                required_only,
            } => {
                let scope = if *required_only {
                    "required checks"
                } else {
                    "checks"
                };
                lines.push(format!("All {count} {scope} passed."));
            }
            PrEvent::NewReviewComments { items } => {
                lines.push("New review feedback:".into());
                for item in items {
                    let state = item
                        .state
                        .as_deref()
                        .map(|s| format!(" [{s}]"))
                        .unwrap_or_default();
                    let snippet = truncate_single_line(&item.body, COMMENT_SNIPPET_CHARS);
                    lines.push(format!(
                        "- {} ({}{}): {}",
                        prompt_safe(&item.author),
                        prompt_safe(&item.kind),
                        state,
                        prompt_safe(&snippet)
                    ));
                }
            }
            PrEvent::MergeConflict => {
                lines.push(
                    "Merge conflict detected: branch needs rebase or merge resolution.".into(),
                );
            }
            PrEvent::Merged => {
                lines.push("Pull request has been merged. PR watch is stopping.".into());
            }
            PrEvent::Closed => {
                lines.push("Pull request has been closed. PR watch is stopping.".into());
            }
        }
    }
    lines.push(String::new());
    lines.push("Review these PR changes and take the appropriate next action.".into());
    lines.join("\n")
}

fn prompt_safe(text: &str) -> String {
    text.escape_debug().to_string()
}

fn truncate_single_line(text: &str, max_chars: usize) -> String {
    let compact = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = compact.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}...")
    } else {
        prefix
    }
}

fn null_as_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Deserialize)]
struct RawPrView {
    number: u64,
    #[serde(default)]
    url: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    mergeable: Option<String>,
    #[serde(default, rename = "mergeStateStatus")]
    merge_state_status: Option<String>,
    #[serde(default, rename = "headRefOid")]
    head_ref_oid: String,
    #[serde(
        default,
        rename = "statusCheckRollup",
        deserialize_with = "null_as_default"
    )]
    status_check_rollup: Vec<RawCheck>,
    #[serde(default, deserialize_with = "null_as_default")]
    reviews: Vec<RawReview>,
    #[serde(default, deserialize_with = "null_as_default")]
    comments: Vec<RawComment>,
}

#[derive(Deserialize)]
struct RawCheck {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    context: Option<String>,
    #[serde(default, rename = "workflowName")]
    workflow_name: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default, rename = "detailsUrl")]
    details_url: Option<String>,
    #[serde(default, rename = "targetUrl")]
    target_url: Option<String>,
    #[serde(default, rename = "isRequired")]
    is_required: bool,
}

#[derive(Deserialize)]
struct RawAuthor {
    #[serde(default)]
    login: String,
}

#[derive(Deserialize)]
struct RawReview {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    author: Option<RawAuthor>,
    #[serde(default)]
    state: String,
    #[serde(default)]
    body: String,
    #[serde(default, rename = "submittedAt")]
    submitted_at: Option<String>,
}

#[derive(Deserialize)]
struct RawComment {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    author: Option<RawAuthor>,
    #[serde(default)]
    body: String,
    #[serde(default, rename = "createdAt")]
    created_at: Option<String>,
}

#[derive(Deserialize)]
struct RawRequiredCheck {
    #[serde(default)]
    name: String,
    #[serde(default)]
    workflow: String,
}

#[derive(Deserialize)]
struct RawInlineComment {
    #[serde(default)]
    id: serde_json::Value,
    #[serde(default)]
    user: Option<RawAuthor>,
    #[serde(default)]
    body: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    line: Option<u64>,
    #[serde(default, rename = "original_line")]
    original_line: Option<u64>,
    #[serde(default, rename = "pull_request_review_id")]
    review_id: serde_json::Value,
}

fn parse_required_checks_json(json: &str) -> Result<Vec<RawRequiredCheck>> {
    serde_json::from_str(json).map_err(|error| eyre!("could not parse gh pr checks JSON: {error}"))
}

fn apply_required_check_status(snapshot: &mut PrSnapshot, required: &[RawRequiredCheck]) {
    for check in &mut snapshot.checks {
        check.is_required = required.iter().any(|required_check| {
            display_check_name(
                required_check.name.trim(),
                Some(required_check.workflow.trim()),
            ) == check.name
                || required_check.name.trim() == check.name
        });
    }
    snapshot.required_checks_known = true;
}

fn parse_inline_review_comments_json(json: &str) -> Result<Vec<ReviewCommentItem>> {
    let raw: Vec<RawInlineComment> = serde_json::from_str(json)
        .map_err(|error| eyre!("could not parse gh inline review comments JSON: {error}"))?;
    Ok(raw
        .into_iter()
        .filter_map(|comment| {
            let body = comment.body.trim().to_owned();
            if body.is_empty() {
                return None;
            }
            let author = comment
                .user
                .map(|user| user.login)
                .filter(|login| !login.is_empty())
                .unwrap_or_else(|| "unknown".into());
            let id = match comment.id {
                serde_json::Value::String(id) if !id.trim().is_empty() => id,
                other if !other.is_null() => other.to_string(),
                _ if !comment.review_id.is_null() => {
                    format!("review-comment:{}", comment.review_id)
                }
                _ => return None,
            };
            let location = match (&comment.path, comment.line.or(comment.original_line)) {
                (Some(path), Some(line)) => format!("{path}:{line}: "),
                (Some(path), None) => format!("{path}: "),
                _ => String::new(),
            };
            Some(ReviewCommentItem {
                id: format!("inline:{id}"),
                kind: "inline review".into(),
                author,
                state: None,
                body: format!("{location}{body}"),
            })
        })
        .collect())
}

fn display_check_name(name: &str, workflow: Option<&str>) -> String {
    match workflow.map(str::trim).filter(|value| !value.is_empty()) {
        Some(workflow) if workflow != name => format!("{workflow}/{name}"),
        _ => name.to_owned(),
    }
}

pub fn parse_gh_pr_json(json: &str) -> Result<PrSnapshot> {
    let raw: RawPrView =
        serde_json::from_str(json).map_err(|error| eyre!("could not parse gh pr JSON: {error}"))?;
    let mut check_map: BTreeMap<String, CheckSummary> = BTreeMap::new();
    for check in raw.status_check_rollup {
        let name = check
            .name
            .or(check.context)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "unnamed-check".into());
        let outcome = classify_check(
            check.status.as_deref(),
            check.conclusion.as_deref(),
            check.state.as_deref(),
        );
        let url = check
            .details_url
            .or(check.target_url)
            .filter(|value| !value.is_empty());
        let workflow = check
            .workflow_name
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        let display_name = display_check_name(&name, workflow.as_deref());
        check_map.insert(
            display_name.clone(),
            CheckSummary {
                name: display_name,
                outcome,
                is_required: check.is_required,
                url,
            },
        );
    }

    let reviews = raw
        .reviews
        .into_iter()
        .filter_map(|review| {
            let state = review.state.trim().to_ascii_uppercase();
            let body = review.body.trim().to_owned();
            if state == "PENDING" {
                return None;
            }
            let author = review
                .author
                .map(|a| a.login)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "unknown".into());
            let id = review
                .id
                .filter(|id| !id.trim().is_empty())
                .unwrap_or_else(|| {
                    format!(
                        "review:{author}:{state}:{}:{}",
                        review.submitted_at.unwrap_or_default(),
                        body.len()
                    )
                });
            Some(ReviewCommentItem {
                id,
                kind: "review".into(),
                author,
                state: (!state.is_empty()).then_some(state),
                body: if body.is_empty() {
                    "(no comment body)".into()
                } else {
                    body
                },
            })
        })
        .collect();

    let comments = raw
        .comments
        .into_iter()
        .filter_map(|comment| {
            let body = comment.body.trim().to_owned();
            if body.is_empty() {
                return None;
            }
            let author = comment
                .author
                .map(|a| a.login)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "unknown".into());
            let id = comment
                .id
                .filter(|id| !id.trim().is_empty())
                .unwrap_or_else(|| {
                    format!(
                        "comment:{author}:{}:{}",
                        comment.created_at.unwrap_or_default(),
                        body.len()
                    )
                });
            Some(ReviewCommentItem {
                id,
                kind: "comment".into(),
                author,
                state: None,
                body,
            })
        })
        .collect();

    let url = if raw.url.trim().is_empty() {
        format!("pr#{}", raw.number)
    } else {
        raw.url
    };

    Ok(PrSnapshot {
        number: raw.number,
        required_checks_known: false,
        url,
        title: raw.title,
        state: PrLifecycleState::from_gh(&raw.state),
        mergeable: raw.mergeable,
        merge_state_status: raw.merge_state_status,
        head_sha: raw.head_ref_oid,
        checks: check_map.into_values().collect(),
        reviews,
        comments,
    })
}

fn classify_check(
    status: Option<&str>,
    conclusion: Option<&str>,
    state: Option<&str>,
) -> CheckOutcome {
    if let Some(conclusion) = conclusion.map(str::trim).filter(|s| !s.is_empty()) {
        return match conclusion.to_ascii_uppercase().as_str() {
            "SUCCESS" | "NEUTRAL" | "SKIPPED" => CheckOutcome::Passed,
            "FAILURE" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" | "STARTUP_FAILURE"
            | "STALE" => CheckOutcome::Failed(conclusion.to_ascii_uppercase()),
            _ => CheckOutcome::Pending,
        };
    }
    if let Some(state) = state.map(str::trim).filter(|s| !s.is_empty()) {
        return match state.to_ascii_uppercase().as_str() {
            "SUCCESS" => CheckOutcome::Passed,
            "FAILURE" | "ERROR" => CheckOutcome::Failed(state.to_ascii_uppercase()),
            _ => CheckOutcome::Pending,
        };
    }
    let _ = status;
    CheckOutcome::Pending
}

pub fn gh_executable() -> PathBuf {
    if let Some(explicit) = std::env::var_os("HYPERLATTICE_GH_BIN")
        && !explicit.is_empty()
    {
        return PathBuf::from(explicit);
    }
    if cfg!(windows)
        && let Some(path) =
            hl_engine::process::path_with_user_bins().or_else(|| std::env::var_os("PATH"))
    {
        for dir in std::env::split_paths(&path) {
            for extension in ["exe", "cmd"] {
                let candidate = dir.join(format!("gh.{extension}"));
                if candidate.is_file() {
                    return candidate;
                }
            }
        }
    }
    PathBuf::from("gh")
}

async fn run_gh_stdout(
    cwd: &Path,
    args: &[String],
    description: &str,
    allow_pending_checks_exit: bool,
) -> Result<String> {
    let gh = gh_executable();
    let mut command = tokio::process::Command::new(&gh);
    command
        .current_dir(cwd)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let output = tokio::time::timeout(Duration::from_secs(GH_TIMEOUT_SECS), command.output())
        .await
        .map_err(|_| eyre!("timed out running {description} after {GH_TIMEOUT_SECS}s"))?
        .map_err(|error| eyre!("could not run {}: {error}", gh.display()))?;

    let pending_checks = allow_pending_checks_exit && output.status.code() == Some(8);
    if !output.status.success() && !pending_checks {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or(description);
        bail!("{detail}");
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn repo_api_parts(url: &str) -> Option<(String, String)> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let mut parts = rest.split('/');
    let host = parts.next()?;
    let owner = parts.next()?;
    let repo = parts.next()?;
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some((host.to_owned(), format!("{owner}/{repo}")))
}

async fn fetch_required_checks(cwd: &Path, pr_ref: Option<&str>) -> Result<Vec<RawRequiredCheck>> {
    let mut args = vec![
        "pr".to_owned(),
        "checks".to_owned(),
        "--required".to_owned(),
        "--json".to_owned(),
        "name,state,workflow,link,bucket".to_owned(),
    ];
    if let Some(pr_ref) = pr_ref.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--".to_owned());
        args.push(pr_ref.to_owned());
    }
    let stdout = run_gh_stdout(cwd, &args, "gh pr checks", true).await?;
    parse_required_checks_json(&stdout)
}

async fn fetch_inline_review_comments(
    cwd: &Path,
    snapshot: &PrSnapshot,
) -> Result<Vec<ReviewCommentItem>> {
    let Some((host, repo)) = repo_api_parts(&snapshot.url) else {
        return Ok(Vec::new());
    };
    let endpoint = format!(
        "repos/{repo}/pulls/{}/comments?per_page=100",
        snapshot.number
    );
    let args = vec!["api".to_owned(), "--hostname".to_owned(), host, endpoint];
    let stdout = run_gh_stdout(cwd, &args, "gh api", false).await?;
    parse_inline_review_comments_json(&stdout)
}

pub async fn fetch_pr_snapshot(cwd: &Path, pr_ref: Option<&str>) -> Result<PrSnapshot> {
    let mut args = vec![
        "pr".to_owned(),
        "view".to_owned(),
        "--json".to_owned(),
        GH_PR_VIEW_FIELDS.to_owned(),
    ];
    if let Some(pr_ref) = pr_ref.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--".to_owned());
        args.push(pr_ref.to_owned());
    }
    let stdout = run_gh_stdout(cwd, &args, "gh pr view", false).await?;
    let mut snapshot = parse_gh_pr_json(&stdout)?;
    let (required, inline) = tokio::join!(
        fetch_required_checks(cwd, pr_ref),
        fetch_inline_review_comments(cwd, &snapshot)
    );
    if let Ok(required) = required {
        apply_required_check_status(&mut snapshot, &required);
    }
    if let Ok(mut inline) = inline {
        snapshot.reviews.append(&mut inline);
    }
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_json(
        state: &str,
        mergeable: &str,
        merge_state: &str,
        head_sha: &str,
        checks_json: &str,
        reviews_json: &str,
        comments_json: &str,
    ) -> String {
        format!(
            r#"{{
                "number": 42,
                "url": "https://github.com/hyperlattice/hyperlattice/pull/42",
                "title": "Add PR watch mode",
                "state": "{state}",
                "mergeable": "{mergeable}",
                "mergeStateStatus": "{merge_state}",
                "headRefOid": "{head_sha}",
                "statusCheckRollup": {checks_json},
                "reviews": {reviews_json},
                "comments": {comments_json}
            }}"#
        )
    }

    #[test]
    fn baseline_then_failed_check_dedupes_and_resets_on_new_commit() {
        let mut state = PrWatchState::default();
        let config = WatchConfig::default();
        let now = Utc::now();

        let pending = parse_gh_pr_json(&sample_json(
            "OPEN",
            "MERGEABLE",
            "CLEAN",
            "aaa111",
            r#"[{"name":"ci","status":"IN_PROGRESS","conclusion":null,"isRequired":true}]"#,
            "[]",
            "[]",
        ))
        .unwrap();
        let d1 = evaluate_poll(&mut state, &pending, &config, now);
        assert!(d1.initialized_now);
        assert!(!d1.should_wake);
        assert!(d1.events.is_empty());

        let failed = parse_gh_pr_json(&sample_json(
            "OPEN",
            "MERGEABLE",
            "UNSTABLE",
            "aaa111",
            r#"[{"name":"ci","status":"COMPLETED","conclusion":"FAILURE","detailsUrl":"https://ci/1","isRequired":true}]"#,
            "[]",
            "[]",
        ))
        .unwrap();
        let d2 = evaluate_poll(&mut state, &failed, &config, now);
        assert!(d2.should_wake);
        assert_eq!(
            d2.events,
            vec![PrEvent::ChecksFailed {
                checks: vec![FailedCheck {
                    name: "ci".into(),
                    reason: "FAILURE".into(),
                    url: Some("https://ci/1".into()),
                }]
            }]
        );

        let d3 = evaluate_poll(&mut state, &failed, &config, now);
        assert!(!d3.should_wake);
        assert!(d3.events.is_empty());

        let failed_new_commit = parse_gh_pr_json(&sample_json(
            "OPEN",
            "MERGEABLE",
            "UNSTABLE",
            "bbb222",
            r#"[{"name":"ci","status":"COMPLETED","conclusion":"FAILURE","detailsUrl":"https://ci/2","isRequired":true}]"#,
            "[]",
            "[]",
        ))
        .unwrap();
        let d4 = evaluate_poll(&mut state, &failed_new_commit, &config, now);
        assert!(d4.should_wake);
        assert!(matches!(
            d4.events.as_slice(),
            [PrEvent::ChecksFailed { .. }]
        ));
    }

    #[test]
    fn required_checks_passing_emits_once_per_commit() {
        let mut state = PrWatchState::default();
        let config = WatchConfig::default();
        let now = Utc::now();

        let pending = parse_gh_pr_json(&sample_json(
            "OPEN",
            "MERGEABLE",
            "BLOCKED",
            "aaa111",
            r#"[
                {"name":"required-ci","status":"IN_PROGRESS","conclusion":null,"isRequired":true},
                {"name":"optional-lint","status":"COMPLETED","conclusion":"FAILURE","isRequired":false}
            ]"#,
            "[]",
            "[]",
        ))
        .unwrap();
        evaluate_poll(&mut state, &pending, &config, now);

        let passed = parse_gh_pr_json(&sample_json(
            "OPEN",
            "MERGEABLE",
            "CLEAN",
            "aaa111",
            r#"[
                {"name":"required-ci","status":"COMPLETED","conclusion":"SUCCESS","isRequired":true},
                {"name":"optional-lint","status":"COMPLETED","conclusion":"FAILURE","isRequired":false}
            ]"#,
            "[]",
            "[]",
        ))
        .unwrap();
        let d2 = evaluate_poll(&mut state, &passed, &config, now);
        assert!(d2.should_wake);
        assert_eq!(
            d2.events,
            vec![PrEvent::RequiredChecksPassed {
                count: 1,
                required_only: true,
            }]
        );

        let d3 = evaluate_poll(&mut state, &passed, &config, now);
        assert!(!d3.should_wake);
        assert!(d3.events.is_empty());
    }

    #[test]
    fn merge_conflict_dedupes_and_ignores_unknown() {
        let mut state = PrWatchState::default();
        let config = WatchConfig::default();
        let now = Utc::now();

        let clean = parse_gh_pr_json(&sample_json(
            "OPEN",
            "MERGEABLE",
            "CLEAN",
            "aaa111",
            "[]",
            "[]",
            "[]",
        ))
        .unwrap();
        evaluate_poll(&mut state, &clean, &config, now);

        let conflict = parse_gh_pr_json(&sample_json(
            "OPEN",
            "CONFLICTING",
            "DIRTY",
            "aaa111",
            "[]",
            "[]",
            "[]",
        ))
        .unwrap();
        let d2 = evaluate_poll(&mut state, &conflict, &config, now);
        assert!(d2.should_wake);
        assert_eq!(d2.events, vec![PrEvent::MergeConflict]);

        let unknown = parse_gh_pr_json(&sample_json(
            "OPEN", "UNKNOWN", "UNKNOWN", "aaa111", "[]", "[]", "[]",
        ))
        .unwrap();
        let d3 = evaluate_poll(&mut state, &unknown, &config, now);
        assert!(!d3.should_wake);

        let d4 = evaluate_poll(&mut state, &conflict, &config, now);
        assert!(!d4.should_wake);
    }

    #[test]
    fn comment_only_wakeup_guardrail_caps_and_resets_on_new_commit() {
        let mut state = PrWatchState::default();
        let config = WatchConfig {
            max_comment_wakeups: 2,
            max_errors: 3,
        };
        let now = Utc::now();

        let initial = parse_gh_pr_json(&sample_json(
            "OPEN",
            "MERGEABLE",
            "CLEAN",
            "aaa111",
            "[]",
            "[]",
            r#"[{"id":"c0","author":{"login":"alice"},"body":"old comment"}]"#,
        ))
        .unwrap();
        let d0 = evaluate_poll(&mut state, &initial, &config, now);
        assert!(!d0.should_wake);

        let c1 = parse_gh_pr_json(&sample_json(
            "OPEN",
            "MERGEABLE",
            "CLEAN",
            "aaa111",
            "[]",
            "[]",
            r#"[
                {"id":"c0","author":{"login":"alice"},"body":"old comment"},
                {"id":"c1","author":{"login":"bob"},"body":"first nit"}
            ]"#,
        ))
        .unwrap();
        let d1 = evaluate_poll(&mut state, &c1, &config, now);
        assert!(d1.should_wake);
        assert_eq!(state.consecutive_comment_only_wakeups, 1);

        let c2 = parse_gh_pr_json(&sample_json(
            "OPEN",
            "MERGEABLE",
            "CLEAN",
            "aaa111",
            "[]",
            r#"[{"id":"r1","author":{"login":"carol"},"state":"CHANGES_REQUESTED","body":"please fix"}]"#,
            r#"[
                {"id":"c0","author":{"login":"alice"},"body":"old comment"},
                {"id":"c1","author":{"login":"bob"},"body":"first nit"}
            ]"#,
        ))
        .unwrap();
        let d2 = evaluate_poll(&mut state, &c2, &config, now);
        assert!(d2.should_wake);
        assert_eq!(state.consecutive_comment_only_wakeups, 2);

        let c3 = parse_gh_pr_json(&sample_json(
            "OPEN",
            "MERGEABLE",
            "CLEAN",
            "aaa111",
            "[]",
            r#"[{"id":"r1","author":{"login":"carol"},"state":"CHANGES_REQUESTED","body":"please fix"}]"#,
            r#"[
                {"id":"c0","author":{"login":"alice"},"body":"old comment"},
                {"id":"c1","author":{"login":"bob"},"body":"first nit"},
                {"id":"c2","author":{"login":"bot"},"body":"third chatter"}
            ]"#,
        ))
        .unwrap();
        let d3 = evaluate_poll(&mut state, &c3, &config, now);
        assert!(!d3.should_wake);
        assert!(
            d3.notice
                .as_deref()
                .unwrap_or_default()
                .contains("suppressing")
        );

        let c4_new_sha = parse_gh_pr_json(&sample_json(
            "OPEN",
            "MERGEABLE",
            "CLEAN",
            "bbb222",
            "[]",
            "[]",
            r#"[
                {"id":"c0","author":{"login":"alice"},"body":"old comment"},
                {"id":"c1","author":{"login":"bob"},"body":"first nit"},
                {"id":"c2","author":{"login":"bot"},"body":"third chatter"},
                {"id":"c3","author":{"login":"bob"},"body":"after push"}
            ]"#,
        ))
        .unwrap();
        let d4 = evaluate_poll(&mut state, &c4_new_sha, &config, now);
        assert!(d4.should_wake);
        assert_eq!(state.consecutive_comment_only_wakeups, 1);
    }

    #[test]
    fn merged_and_closed_stop_watcher_and_dedupe() {
        let mut state = PrWatchState::default();
        let config = WatchConfig::default();
        let now = Utc::now();

        let merged = parse_gh_pr_json(&sample_json(
            "MERGED", "UNKNOWN", "UNKNOWN", "aaa111", "[]", "[]", "[]",
        ))
        .unwrap();
        let d1 = evaluate_poll(&mut state, &merged, &config, now);
        assert_eq!(d1.stop, Some(StopReason::Merged));
        assert_eq!(d1.events, vec![PrEvent::Merged]);
        assert!(d1.should_wake);

        let d2 = evaluate_poll(&mut state, &merged, &config, now);
        assert_eq!(d2.stop, Some(StopReason::Merged));
        assert!(d2.events.is_empty());
        assert!(!d2.should_wake);

        let mut closed_state = PrWatchState::default();
        let closed = parse_gh_pr_json(&sample_json(
            "CLOSED", "UNKNOWN", "UNKNOWN", "aaa111", "[]", "[]", "[]",
        ))
        .unwrap();
        let c1 = evaluate_poll(&mut closed_state, &closed, &config, now);
        assert_eq!(c1.stop, Some(StopReason::Closed));
        assert_eq!(c1.events, vec![PrEvent::Closed]);
    }

    #[test]
    fn repeated_read_errors_trigger_stop_guardrail() {
        let config = WatchConfig {
            max_comment_wakeups: 3,
            max_errors: 3,
        };
        let mut errors = 0;
        assert!(!record_read_error(&mut errors, "network down", &config).stop);
        assert!(!record_read_error(&mut errors, "network down", &config).stop);
        let third = record_read_error(&mut errors, "network down", &config);
        assert!(third.stop);
        assert_eq!(third.consecutive_errors, 3);
        assert!(third.notice.contains("stopped after 3 consecutive"));
    }

    #[test]
    fn null_review_collections_parse_as_empty() {
        let json = r#"{
            "number": 42,
            "url": "https://github.com/org/repo/pull/42",
            "title": "Null collections",
            "state": "OPEN",
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "headRefOid": "abc",
            "statusCheckRollup": null,
            "reviews": null,
            "comments": null
        }"#;
        let snapshot = parse_gh_pr_json(json).unwrap();
        assert!(snapshot.checks.is_empty());
        assert!(snapshot.reviews.is_empty());
        assert!(snapshot.comments.is_empty());
    }

    #[test]
    fn empty_commented_reviews_and_duplicate_check_names_are_retained() {
        let snapshot = parse_gh_pr_json(&sample_json(
            "OPEN",
            "MERGEABLE",
            "UNSTABLE",
            "abc",
            r#"[
                {"name":"test","workflowName":"CI","status":"COMPLETED","conclusion":"SUCCESS"},
                {"name":"test","workflowName":"Deploy","status":"COMPLETED","conclusion":"FAILURE"}
            ]"#,
            r#"[{"id":"r1","author":{"login":"octo"},"state":"COMMENTED","body":""}]"#,
            "[]",
        ))
        .unwrap();
        assert_eq!(snapshot.checks.len(), 2);
        assert!(snapshot.checks.iter().any(|check| check.name == "CI/test"));
        assert!(
            snapshot
                .checks
                .iter()
                .any(|check| check.name == "Deploy/test")
        );
        assert_eq!(snapshot.reviews.len(), 1);
        assert_eq!(snapshot.reviews[0].body, "(no comment body)");
    }

    #[test]
    fn required_check_output_overrides_optional_rollup_metadata() {
        let mut snapshot = parse_gh_pr_json(&sample_json(
            "OPEN",
            "MERGEABLE",
            "CLEAN",
            "abc",
            r#"[
                {"name":"test","workflowName":"CI","status":"COMPLETED","conclusion":"SUCCESS","isRequired":false},
                {"name":"lint","workflowName":"CI","status":"COMPLETED","conclusion":"FAILURE","isRequired":false}
            ]"#,
            "[]",
            "[]",
        ))
        .unwrap();
        let required = parse_required_checks_json(
            r#"[{"name":"test","workflow":"CI","state":"SUCCESS","bucket":"pass"}]"#,
        )
        .unwrap();
        apply_required_check_status(&mut snapshot, &required);
        let ci_test = snapshot
            .checks
            .iter()
            .find(|check| check.name == "CI/test")
            .unwrap();
        let ci_lint = snapshot
            .checks
            .iter()
            .find(|check| check.name == "CI/lint")
            .unwrap();
        assert!(ci_test.is_required);
        assert!(!ci_lint.is_required);
        assert!(snapshot.required_checks_known);
    }

    #[test]
    fn inline_review_comments_parse_with_location_and_stable_ids() {
        let comments = parse_inline_review_comments_json(
            r#"[
                {
                    "id": 123,
                    "user": {"login": "reviewer"},
                    "body": "Please handle this edge case.",
                    "path": "crates/tui/src/app.rs",
                    "line": 42,
                    "pull_request_review_id": 99
                },
                {
                    "id": 124,
                    "user": {"login": "reviewer"},
                    "body": "",
                    "path": "crates/tui/src/app.rs",
                    "line": 43,
                    "pull_request_review_id": 99
                }
            ]"#,
        )
        .unwrap();
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0].id, "inline:123");
        assert_eq!(comments[0].kind, "inline review");
        assert!(comments[0].body.starts_with("crates/tui/src/app.rs:42: "));
    }

    #[test]
    fn corrupt_store_is_backed_up_and_recovered() {
        let dir = tempfile::tempdir().unwrap();
        let path = PrWatchStore::path(dir.path());
        std::fs::create_dir_all(dir.path()).unwrap();
        std::fs::write(&path, "not json").unwrap();
        let (store, warning) = PrWatchStore::load_recovering(&path).unwrap();
        assert!(store.watches.is_empty());
        assert!(warning.unwrap().contains("corrupt"));
        assert!(!path.exists());
        assert!(std::fs::read_dir(dir.path()).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".corrupt.")
        }));
    }

    #[test]
    fn store_roundtrips_persisted_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = PrWatchStore::path(dir.path());
        let mut store = PrWatchStore::default();
        let mut state = PrWatchState {
            url: "https://github.com/org/repo/pull/7".into(),
            number: 7,
            title: "Test PR".into(),
            initialized: true,
            head_sha: "abc123".into(),
            ..PrWatchState::default()
        };
        state.seen_comment_ids.insert("c1".into());
        store.watches.insert(state.url.clone(), state);
        store.save(&path).unwrap();

        let loaded = PrWatchStore::load(&path).unwrap();
        assert_eq!(loaded.watches.len(), 1);
        assert!(
            loaded.watches["https://github.com/org/repo/pull/7"]
                .seen_comment_ids
                .contains("c1")
        );
    }
}

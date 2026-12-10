use super::tail::{
    CloudWorkerCache, MessagePageMetadata, MessagePageParser, MessageTail, WorkerStatusSnapshot,
};
use super::types::{
    CreateSessionRequest, DevinMessage, DevinSession, Page, SessionsQuery, SessionsSyncState,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::fmt;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const DEFAULT_API_BASE: &str = "https://api.devin.ai";
const MESSAGE_PAGE_SIZE: u32 = 200;

#[derive(Clone, PartialEq, Eq)]
pub struct DevinCloudApi {
    base_url: String,
    org_id: String,
    token: String,
    timeout: Duration,
}

impl fmt::Debug for DevinCloudApi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DevinCloudApi")
            .field("base_url", &self.base_url)
            .field("org_id", &self.org_id)
            .field("token", &"<redacted>")
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl DevinCloudApi {
    pub fn new(org_id: impl Into<String>, token: impl Into<String>) -> Result<Self, CloudError> {
        Self::with_base_url(DEFAULT_API_BASE, org_id, token)
    }

    pub fn with_base_url(
        base_url: impl Into<String>,
        org_id: impl Into<String>,
        token: impl Into<String>,
    ) -> Result<Self, CloudError> {
        let base_url = base_url.into().trim_end_matches('/').to_owned();
        let org_id = org_id.into();
        let token = token.into();
        let loopback_http = is_loopback_http_url(&base_url);
        if base_url.is_empty() || !(base_url.starts_with("https://") || loopback_http) {
            return Err(CloudError::InvalidConfiguration(
                "Devin API base URL must use https",
            ));
        }
        if org_id.trim().is_empty() {
            return Err(CloudError::InvalidConfiguration(
                "Devin organization id is empty",
            ));
        }
        if token.trim().is_empty() {
            return Err(CloudError::InvalidConfiguration("Devin API token is empty"));
        }
        Ok(Self {
            base_url,
            org_id,
            token,
            timeout: Duration::from_secs(60),
        })
    }

    pub fn from_env() -> Result<Self, CloudError> {
        let org_id = std::env::var("DEVIN_ORG_ID")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .ok_or(CloudError::InvalidConfiguration("DEVIN_ORG_ID is not set"))?;
        let token = std::env::var("DEVIN_API_KEY")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .ok_or(CloudError::InvalidConfiguration("DEVIN_API_KEY is not set"))?;
        let base = std::env::var("DEVIN_API_BASE_URL")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_API_BASE.to_owned());
        Self::with_base_url(base, org_id, token)
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn org_id(&self) -> &str {
        &self.org_id
    }

    fn sessions_url(&self) -> String {
        format!(
            "{}/v3/organizations/{}/sessions",
            self.base_url,
            path_segment(&self.org_id)
        )
    }

    fn session_url(&self, session_id: &str) -> String {
        format!("{}/{}", self.sessions_url(), path_segment(session_id))
    }

    pub async fn create_session(
        &self,
        request: &CreateSessionRequest,
    ) -> Result<DevinSession, CloudError> {
        let body = serde_json::to_vec(request)
            .map_err(|_| CloudError::InvalidRequest("could not encode create-session request"))?;
        self.request_json("POST", &self.sessions_url(), Some(body))
            .await
    }

    pub async fn get_session(&self, session_id: &str) -> Result<DevinSession, CloudError> {
        self.request_json("GET", &self.session_url(session_id), None)
            .await
    }

    pub async fn list_sessions(
        &self,
        query: &SessionsQuery,
    ) -> Result<Page<DevinSession>, CloudError> {
        let mut url = self.sessions_url();
        let encoded = encode_sessions_query(query);
        if !encoded.is_empty() {
            url.push('?');
            url.push_str(&encoded);
        }
        self.request_json("GET", &url, None).await
    }

    pub async fn send_message(
        &self,
        session_id: &str,
        message: &str,
    ) -> Result<DevinSession, CloudError> {
        #[derive(serde::Serialize)]
        struct Send<'a> {
            message: &'a str,
        }
        let body = serde_json::to_vec(&Send { message })
            .map_err(|_| CloudError::InvalidRequest("could not encode message request"))?;
        let url = format!("{}/messages", self.session_url(session_id));
        self.request_json("POST", &url, Some(body)).await
    }

    pub async fn terminate_session(&self, session_id: &str) -> Result<DevinSession, CloudError> {
        self.request_json("DELETE", &self.session_url(session_id), None)
            .await
    }

    pub async fn list_messages_page(
        &self,
        session_id: &str,
        after: Option<&str>,
    ) -> Result<Page<DevinMessage>, CloudError> {
        let url = self.messages_url(session_id, after);
        self.request_json("GET", &url, None).await
    }

    fn messages_url(&self, session_id: &str, after: Option<&str>) -> String {
        let mut serializer = form_urlencoded::Serializer::new(String::new());
        serializer.append_pair("first", &MESSAGE_PAGE_SIZE.to_string());
        if let Some(after) = after.filter(|after| !after.is_empty()) {
            serializer.append_pair("after", after);
        }
        format!(
            "{}/messages?{}",
            self.session_url(session_id),
            serializer.finish()
        )
    }

    /// Scans the organization session directory incrementally.
    ///
    /// The first scan walks every matching page. Later scans use the API's
    /// `updated_after` filter with a small overlap and invoke `visit` once per
    /// returned session. The callback is invoked as each bounded page is
    /// decoded, so callers can maintain compact projections instead of
    /// materializing the complete directory. Visits must be idempotent because
    /// overlap sessions can be reported again. Server-side filters should be
    /// immutable for correct incremental membership; a session that stops
    /// matching a mutable filter (for example a tag filter) is not returned as
    /// a deletion tombstone by this API.
    pub async fn scan_changed_sessions<F>(
        &self,
        query: &SessionsQuery,
        state: &mut SessionsSyncState,
        mut visit: F,
    ) -> Result<SessionsSyncStats, CloudError>
    where
        F: FnMut(DevinSession),
    {
        let started_at = chrono::Utc::now().timestamp();
        let initial = state.is_initial();
        let mut query = query.clone();
        query.first.get_or_insert(200);
        if !initial {
            query.updated_after = state.overlap_start();
            query.after = None;
        }

        let mut stats = SessionsSyncStats {
            initial,
            ..SessionsSyncStats::default()
        };
        let mut highest_updated_at = None;
        let mut after = query.after.clone();
        let mut page_query = query;
        loop {
            page_query.after = after.clone();
            let page = self.list_sessions(&page_query).await?;
            stats.pages = stats.pages.saturating_add(1);
            stats.sessions = stats.sessions.saturating_add(page.items.len());
            for session in page.items {
                highest_updated_at = Some(
                    highest_updated_at.map_or(session.updated_at, |current: i64| {
                        current.max(session.updated_at)
                    }),
                );
                visit(session);
            }
            if page.has_next_page {
                after = page.end_cursor;
                if after.is_none() {
                    return Err(CloudError::InvalidResponse(
                        "session page omitted its continuation cursor",
                    ));
                }
            } else {
                break;
            }
        }
        state.finish_scan(started_at, highest_updated_at);
        Ok(stats)
    }

    /// Polls multiple workers with bounded concurrency.
    ///
    /// Each worker still performs its status check before any transcript sync,
    /// but independent workers overlap their network round trips. `max_in_flight`
    /// bounds concurrent curl processes, parser state, and kernel buffers; results
    /// are returned in completion order rather than input order.
    pub async fn poll_workers_tail<'a, I, S>(
        &self,
        workers: I,
        max_in_flight: usize,
    ) -> Vec<(String, Result<WorkerPollOutcome, CloudError>)>
    where
        I: IntoIterator<Item = (S, &'a mut CloudWorkerCache)>,
        S: AsRef<str>,
    {
        use futures_util::StreamExt as _;

        futures_util::stream::iter(workers)
            .map(|(session_id, cache)| {
                let session_id = session_id.as_ref().to_owned();
                async move {
                    let outcome = self.poll_worker_tail(&session_id, cache).await;
                    (session_id, outcome)
                }
            })
            .buffer_unordered(max_in_flight.max(1))
            .collect()
            .await
    }

    /// Poll session status first and synchronize the transcript only when its
    /// fingerprint changed. Message polling resumes at the start of the final
    /// page (rather than the beginning of the transcript); the overlap is
    /// deduplicated by `MessageTail`. This bounds steady-state work to one small
    /// status request, and active-sync work to at most one overlapping page plus
    /// newly appended messages after the initial backfill.
    pub async fn poll_worker_tail(
        &self,
        session_id: &str,
        cache: &mut CloudWorkerCache,
    ) -> Result<WorkerPollOutcome, CloudError> {
        let session = self.get_session(session_id).await?;
        let snapshot = WorkerStatusSnapshot::from(&session);
        self.sync_worker_tail_snapshot(session_id, snapshot, cache)
            .await
    }

    /// Synchronizes one transcript from an already-known status snapshot. Fleet
    /// synchronization uses this to avoid a redundant per-worker status request
    /// after the directory scan has supplied the same fingerprint.
    pub async fn sync_worker_tail_snapshot(
        &self,
        session_id: &str,
        snapshot: WorkerStatusSnapshot,
        cache: &mut CloudWorkerCache,
    ) -> Result<WorkerPollOutcome, CloudError> {
        if !cache.begin_session_sync(snapshot) {
            return Ok(WorkerPollOutcome::Unchanged { snapshot });
        }

        let mut pages = 0usize;
        let mut after = cache.message_cursor().map(str::to_owned);
        loop {
            let page_start = after.clone();
            let page = self
                .stream_messages_page(session_id, page_start.as_deref(), cache.tail_mut())
                .await?;
            pages = pages.saturating_add(1);
            if page.has_next_page {
                after = page.end_cursor.clone();
                if after.is_none() {
                    return Err(CloudError::InvalidResponse(
                        "message page omitted its continuation cursor",
                    ));
                }
            } else {
                cache.set_message_cursor(page_start);
                break;
            }
        }
        cache.finish_message_sync();
        Ok(WorkerPollOutcome::Updated {
            snapshot,
            pages,
            tail: cache.tail().stats(),
        })
    }

    /// Synchronizes transcripts for workers whose snapshots are already known,
    /// with bounded concurrency and no duplicate status requests.
    pub async fn sync_workers_tail_snapshots<'a, I, S>(
        &self,
        workers: I,
        max_in_flight: usize,
    ) -> Vec<(String, Result<WorkerPollOutcome, CloudError>)>
    where
        I: IntoIterator<Item = (S, WorkerStatusSnapshot, &'a mut CloudWorkerCache)>,
        S: AsRef<str>,
    {
        use futures_util::StreamExt as _;

        futures_util::stream::iter(workers)
            .map(|(session_id, snapshot, cache)| {
                let session_id = session_id.as_ref().to_owned();
                async move {
                    let outcome = self
                        .sync_worker_tail_snapshot(&session_id, snapshot, cache)
                        .await;
                    (session_id, outcome)
                }
            })
            .buffer_unordered(max_in_flight.max(1))
            .collect()
            .await
    }

    /// Streams one message page directly from curl's stdout into the incremental
    /// parser. Only the trailing HTTP status and the current JSON object are
    /// held in memory; the response body itself is never materialized.
    pub async fn stream_messages_page(
        &self,
        session_id: &str,
        after: Option<&str>,
        tail: &mut MessageTail,
    ) -> Result<MessagePageMetadata, CloudError> {
        let url = self.messages_url(session_id, after);
        let authorization = format!("Authorization: Bearer {}\n", self.token);
        let timeout = self.timeout.as_secs().max(1).to_string();
        let protocol = if self.base_url.starts_with("https://") {
            "=https"
        } else {
            "=http,https"
        };
        let mut child = crate::process::command(if cfg!(windows) { "curl.exe" } else { "curl" })
            .args([
                "--disable",
                "--silent",
                "--proto",
                protocol,
                "--max-time",
                &timeout,
                "--header",
                "Accept: application/json",
                "--header",
                "@-",
                "--write-out",
                "\n%{http_code}",
                &url,
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| CloudError::Transport("could not start curl for the Devin API"))?;
        let mut stdin = child.stdin.take().ok_or(CloudError::Transport(
            "could not write the Devin API authorization",
        ))?;
        stdin
            .write_all(authorization.as_bytes())
            .await
            .map_err(|_| CloudError::Transport("could not write the Devin API authorization"))?;
        drop(stdin);
        let mut stdout = child.stdout.take().ok_or(CloudError::Transport(
            "could not read the Devin API response",
        ))?;
        let mut parser = MessagePageParser::new();
        let mut held = Vec::with_capacity(4096);
        let mut error_preview = Vec::with_capacity(4096);
        let mut chunk = [0u8; 16 * 1024];
        loop {
            let read = stdout
                .read(&mut chunk)
                .await
                .map_err(|_| CloudError::Transport("could not read the Devin API response"))?;
            if read == 0 {
                break;
            }
            held.extend_from_slice(&chunk[..read]);
            if error_preview.len() < 4096 {
                let room = 4096 - error_preview.len();
                error_preview.extend_from_slice(&chunk[..read.min(room)]);
            }
            if held.len() > 4 {
                let split = held.len() - 4;
                parser.feed(&held[..split], tail)?;
                held.drain(..split);
            }
        }
        let exit = child
            .wait()
            .await
            .map_err(|_| CloudError::Transport("could not wait for the Devin API request"))?;
        if !exit.success() {
            return Err(CloudError::Transport("curl could not reach the Devin API"));
        }
        let status = parse_status_suffix(&held).ok_or(CloudError::InvalidResponse(
            "missing Devin API status suffix",
        ))?;
        if status != 200 {
            return Err(api_error(status, &error_preview));
        }
        Ok(parser.finish()?)
    }

    async fn request_json<T: DeserializeOwned>(
        &self,
        method: &str,
        url: &str,
        body: Option<Vec<u8>>,
    ) -> Result<T, CloudError> {
        let (status, bytes) = self.request_bytes(method, url, body).await?;
        if status != 200 {
            return Err(api_error(status, &bytes));
        }
        sonic_rs::from_slice(&bytes)
            .map_err(|_| CloudError::InvalidResponse("invalid Devin API JSON"))
    }

    async fn request_bytes(
        &self,
        method: &str,
        url: &str,
        body: Option<Vec<u8>>,
    ) -> Result<(u16, Vec<u8>), CloudError> {
        let authorization = format!("Authorization: Bearer {}\n", self.token);
        let timeout = self.timeout.as_secs().max(1).to_string();
        let protocol = if self.base_url.starts_with("https://") {
            "=https"
        } else {
            "=http,https"
        };
        let mut command = crate::process::command(if cfg!(windows) { "curl.exe" } else { "curl" });
        command
            .args([
                "--disable",
                "--silent",
                "--proto",
                protocol,
                "--max-time",
                &timeout,
                "--max-filesize",
                "16777216",
                "--header",
                "Accept: application/json",
                "--header",
                "@-",
                "--write-out",
                "\n%{http_code}",
                "--request",
                method,
                url,
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let body_file = if let Some(body) = body {
            use std::io::Write as _;
            let mut file = tempfile::NamedTempFile::new()
                .map_err(|_| CloudError::Transport("could not buffer the Devin API request"))?;
            file.write_all(&body)
                .map_err(|_| CloudError::Transport("could not buffer the Devin API request"))?;
            command
                .args([
                    "--header",
                    "Content-Type: application/json",
                    "--data-binary",
                ])
                .arg(format!("@{}", file.path().display()));
            Some(file)
        } else {
            None
        };
        command.stdin(std::process::Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|_| CloudError::Transport("could not start curl for the Devin API"))?;
        let mut stdin = child.stdin.take().ok_or(CloudError::Transport(
            "could not write the Devin API authorization",
        ))?;
        stdin
            .write_all(authorization.as_bytes())
            .await
            .map_err(|_| CloudError::Transport("could not write the Devin API authorization"))?;
        drop(stdin);
        let output = child
            .wait_with_output()
            .await
            .map_err(|_| CloudError::Transport("could not read the Devin API response"))?;
        if !output.status.success() {
            return Err(CloudError::Transport("curl could not reach the Devin API"));
        }
        let split = output
            .stdout
            .iter()
            .rposition(|byte| *byte == b'\n')
            .ok_or(CloudError::InvalidResponse(
                "missing Devin API status suffix",
            ))?;
        let (body, status) = output.stdout.split_at(split);
        let status = std::str::from_utf8(&status[1..])
            .ok()
            .and_then(|status| status.trim().parse::<u16>().ok())
            .ok_or(CloudError::InvalidResponse(
                "invalid Devin API status suffix",
            ))?;
        drop(body_file);
        Ok((status, body.to_vec()))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionsSyncStats {
    pub pages: usize,
    pub sessions: usize,
    pub initial: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkerPollOutcome {
    Unchanged {
        snapshot: WorkerStatusSnapshot,
    },
    Updated {
        snapshot: WorkerStatusSnapshot,
        pages: usize,
        tail: super::tail::TailStats,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CloudError {
    InvalidConfiguration(&'static str),
    InvalidRequest(&'static str),
    Transport(&'static str),
    InvalidResponse(&'static str),
    Api { status: u16, message: String },
    MessageParse(String),
}

impl fmt::Display for CloudError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfiguration(message) => {
                write!(f, "invalid Devin Cloud configuration: {message}")
            }
            Self::InvalidRequest(message) => write!(f, "invalid Devin Cloud request: {message}"),
            Self::Transport(message) => write!(f, "Devin Cloud transport failed: {message}"),
            Self::InvalidResponse(message) => write!(f, "invalid Devin Cloud response: {message}"),
            Self::Api { status, message } => {
                write!(f, "Devin API returned HTTP {status}: {message}")
            }
            Self::MessageParse(message) => write!(f, "invalid Devin message stream: {message}"),
        }
    }
}

impl std::error::Error for CloudError {}

impl From<super::tail::MessageParseError> for CloudError {
    fn from(error: super::tail::MessageParseError) -> Self {
        Self::MessageParse(error.to_string())
    }
}

#[derive(Deserialize)]
struct ProblemDetail {
    detail: Option<serde_json::Value>,
    title: Option<String>,
}

fn api_error(status: u16, bytes: &[u8]) -> CloudError {
    let problem = serde_json::from_slice::<ProblemDetail>(bytes).ok();
    let detail = problem
        .as_ref()
        .and_then(|problem| problem.detail.as_ref())
        .map(|detail| match detail {
            serde_json::Value::String(text) => text.clone(),
            other => other.to_string(),
        })
        .or_else(|| problem.and_then(|problem| problem.title))
        .filter(|message| !message.trim().is_empty())
        .map(|message| message.chars().take(300).collect())
        .unwrap_or_else(|| "Devin API request failed".to_owned());
    CloudError::Api {
        status,
        message: detail,
    }
}

fn is_loopback_http_url(base_url: &str) -> bool {
    let Some(rest) = base_url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .rsplit('@')
        .next()
        .unwrap_or_default();
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost") || host == "::1"
}

fn parse_status_suffix(bytes: &[u8]) -> Option<u16> {
    if bytes.len() != 4 || bytes[0] != b'\n' {
        return None;
    }
    std::str::from_utf8(&bytes[1..]).ok()?.parse().ok()
}

fn path_segment(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for &byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push('%');
            encoded.push(HEX[(byte >> 4) as usize] as char);
            encoded.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    encoded
}

fn encode_sessions_query(query: &SessionsQuery) -> String {
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    if let Some(first) = query.first {
        serializer.append_pair("first", &first.clamp(1, 200).to_string());
    }
    if let Some(after) = &query.after {
        serializer.append_pair("after", after);
    }
    if let Some(created_after) = query.created_after {
        serializer.append_pair("created_after", &created_after.to_string());
    }
    if let Some(created_before) = query.created_before {
        serializer.append_pair("created_before", &created_before.to_string());
    }
    if let Some(updated_after) = query.updated_after {
        serializer.append_pair("updated_after", &updated_after.to_string());
    }
    if let Some(updated_before) = query.updated_before {
        serializer.append_pair("updated_before", &updated_before.to_string());
    }
    if let Some(is_archived) = query.is_archived {
        serializer.append_pair("is_archived", if is_archived { "true" } else { "false" });
    }
    if let Some(parent_session_id) = &query.parent_session_id {
        serializer.append_pair("parent_session_id", parent_session_id);
    }
    if let Some(playbook_id) = &query.playbook_id {
        serializer.append_pair("playbook_id", playbook_id);
    }
    if let Some(schedule_id) = &query.schedule_id {
        serializer.append_pair("schedule_id", schedule_id);
    }
    for (key, values) in [
        ("tags", &query.tags),
        ("session_ids", &query.session_ids),
        ("user_ids", &query.user_ids),
        ("service_user_ids", &query.service_user_ids),
        ("automation_ids", &query.automation_ids),
        ("repo_names", &query.repo_names),
        ("origins", &query.origins),
        ("skills", &query.skills),
    ] {
        for value in values {
            serializer.append_pair(key, value);
        }
    }
    serializer.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_tokens_from_debug_output() {
        let api = DevinCloudApi::new("org-test", "cog_secret").unwrap();
        let debug = format!("{api:?}");
        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains("cog_secret"));
    }

    #[test]
    fn percent_encodes_path_segments() {
        assert_eq!(path_segment("org abc/def"), "org%20abc%2Fdef");
    }

    #[test]
    fn loopback_http_detection_requires_an_exact_loopback_host() {
        assert!(is_loopback_http_url("http://127.0.0.1:8080"));
        assert!(is_loopback_http_url("http://localhost"));
        assert!(is_loopback_http_url("http://[::1]:8080"));
        assert!(!is_loopback_http_url("http://127.0.0.1.example.invalid"));
        assert!(!is_loopback_http_url("https://127.0.0.1"));
    }

    #[test]
    fn encodes_flat_sessions_query_parameters() {
        let query = SessionsQuery {
            first: Some(500),
            after: Some("cursor value".to_owned()),
            updated_after: Some(42),
            tags: vec!["one".to_owned(), "two".to_owned()],
            session_ids: vec!["devin-abc".to_owned()],
            ..SessionsQuery::default()
        };
        let encoded = encode_sessions_query(&query);
        assert!(encoded.contains("first=200"));
        assert!(encoded.contains("after=cursor+value"));
        assert!(encoded.contains("updated_after=42"));
        assert!(encoded.contains("tags=one"));
        assert!(encoded.contains("tags=two"));
        assert!(encoded.contains("session_ids=devin-abc"));
    }

    #[test]
    fn parses_write_out_status_suffix() {
        assert_eq!(parse_status_suffix(b"\n200"), Some(200));
        assert_eq!(parse_status_suffix(b"\n429"), Some(429));
        assert_eq!(parse_status_suffix(b"x\n200"), None);
    }
}

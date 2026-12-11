use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CloudWorkerState {
    Pending,
    Running,
    WaitingForApproval,
    WaitingForInput,
    Done,
    Failed,
    Cancelled,
    Suspended,
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DevinSessionStatus {
    New,
    Claimed,
    Running,
    Exit,
    Error,
    Suspended,
    Resuming,
    #[default]
    #[serde(other)]
    Unknown,
}

impl DevinSessionStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Exit | Self::Error)
    }

    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::New | Self::Claimed | Self::Running | Self::Resuming
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DevinSessionStatusDetail {
    Working,
    WaitingForUser,
    WaitingForApproval,
    Finished,
    Inactivity,
    UserRequest,
    UsageLimitExceeded,
    OutOfCredits,
    OutOfQuota,
    NoQuotaAllocation,
    PaymentDeclined,
    OrgUsageLimitExceeded,
    UserUsageLimitExceeded,
    TotalSessionLimitExceeded,
    ContractExpired,
    Error,
    #[serde(other)]
    Unknown,
}

impl DevinSessionStatusDetail {
    pub fn waits_for_user(self) -> bool {
        matches!(self, Self::WaitingForUser | Self::WaitingForApproval)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionPullRequest {
    pub pr_url: String,
    pub pr_state: Option<String>,
}

/// The compact subset of the v3 session response needed by the orchestrator.
///
/// The API may add fields over time; unknown fields are deliberately ignored so
/// polling large session lists does not allocate for data the worker backend
/// never reads.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DevinSession {
    pub session_id: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub status: DevinSessionStatus,
    #[serde(default)]
    pub status_detail: Option<DevinSessionStatusDetail>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub org_id: Option<String>,
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub parent_session_id: Option<String>,
    #[serde(default)]
    pub child_session_ids: Option<Vec<String>>,
    #[serde(default)]
    pub playbook_id: Option<String>,
    #[serde(default)]
    pub automation_id: Option<String>,
    #[serde(default)]
    pub service_user_id: Option<String>,
    #[serde(default)]
    pub devin_mode: Option<String>,
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub subcategory: Option<String>,
    #[serde(default)]
    pub is_archived: bool,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub acus_consumed: f64,
    #[serde(default)]
    pub on_demand_usage: Option<f64>,
    #[serde(default)]
    pub pull_requests: Vec<SessionPullRequest>,
}

pub fn cloud_worker_state(
    status: DevinSessionStatus,
    status_detail: Option<DevinSessionStatusDetail>,
) -> CloudWorkerState {
    use DevinSessionStatusDetail as Detail;
    match status {
        DevinSessionStatus::New | DevinSessionStatus::Claimed | DevinSessionStatus::Resuming => {
            CloudWorkerState::Pending
        }
        DevinSessionStatus::Running => match status_detail {
            Some(Detail::WaitingForApproval) => CloudWorkerState::WaitingForApproval,
            Some(Detail::WaitingForUser) => CloudWorkerState::WaitingForInput,
            Some(Detail::Finished) => CloudWorkerState::Done,
            _ => CloudWorkerState::Running,
        },
        DevinSessionStatus::Exit => match status_detail {
            Some(Detail::UserRequest) => CloudWorkerState::Cancelled,
            Some(Detail::Error) => CloudWorkerState::Failed,
            _ => CloudWorkerState::Done,
        },
        DevinSessionStatus::Error => CloudWorkerState::Failed,
        DevinSessionStatus::Suspended => CloudWorkerState::Suspended,
        DevinSessionStatus::Unknown => CloudWorkerState::Unknown,
    }
}

impl DevinSession {
    /// Maps the provider-specific status pair onto the orchestrator's cloud
    /// worker state machine without exposing the rest of the API payload.
    pub fn worker_state(&self) -> CloudWorkerState {
        cloud_worker_state(self.status, self.status_detail)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    #[serde(default)]
    pub end_cursor: Option<String>,
    #[serde(default)]
    pub has_next_page: bool,
    #[serde(default)]
    pub total: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageSource {
    Devin,
    User,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DevinMessage {
    pub event_id: String,
    pub source: MessageSource,
    pub message: String,
    pub created_at: i64,
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSecret {
    pub key: String,
    pub value: String,
    #[serde(default = "default_true")]
    pub sensitive: bool,
}

impl SessionSecret {
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
            sensitive: true,
        }
    }
}

impl std::fmt::Debug for SessionSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionSecret")
            .field("key", &self.key)
            .field("value", &"<redacted>")
            .field("sensitive", &self.sensitive)
            .finish()
    }
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityProfile {
    pub profile_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct CreateSessionRequest {
    pub prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub devin_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub create_as_user_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playbook_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_playbook_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repos: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachment_urls: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub knowledge_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub security_profile: Option<SecurityProfile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_links: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_secrets: Option<Vec<SessionSecret>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bypass_approval: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_acu_limit: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_output_required: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_output_schema: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resumable: Option<bool>,
}

impl CreateSessionRequest {
    pub fn new(prompt: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionsQuery {
    pub first: Option<u32>,
    pub after: Option<String>,
    pub created_after: Option<i64>,
    pub created_before: Option<i64>,
    pub updated_after: Option<i64>,
    pub updated_before: Option<i64>,
    pub is_archived: Option<bool>,
    pub parent_session_id: Option<String>,
    pub playbook_id: Option<String>,
    pub schedule_id: Option<String>,
    pub tags: Vec<String>,
    pub session_ids: Vec<String>,
    pub user_ids: Vec<String>,
    pub service_user_ids: Vec<String>,
    pub automation_ids: Vec<String>,
    pub repo_names: Vec<String>,
    pub origins: Vec<String>,
    pub skills: Vec<String>,
}

pub(crate) const SESSION_SYNC_OVERLAP_SECONDS: i64 = 2;

/// Cursor state for incremental session-directory synchronization.
///
/// The API exposes `updated_after` as a filter rather than a durable cursor.
/// To avoid losing updates that race with a multi-page scan, the state records
/// when the previous successful scan started and deliberately overlaps it by
/// two seconds on the next scan. Consumers must therefore upsert sessions
/// idempotently by `session_id`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionsSyncState {
    refresh_after: Option<i64>,
    highest_updated_at: Option<i64>,
    completed_scans: u64,
}

impl SessionsSyncState {
    pub fn is_initial(&self) -> bool {
        self.refresh_after.is_none()
    }

    pub fn refresh_after(&self) -> Option<i64> {
        self.refresh_after
    }

    pub fn highest_updated_at(&self) -> Option<i64> {
        self.highest_updated_at
    }

    pub fn completed_scans(&self) -> u64 {
        self.completed_scans
    }

    pub(crate) fn overlap_start(&self) -> Option<i64> {
        self.refresh_after
            .map(|updated_after| updated_after.saturating_sub(SESSION_SYNC_OVERLAP_SECONDS))
    }

    pub(crate) fn finish_scan(&mut self, started_at: i64, highest_updated_at: Option<i64>) {
        self.refresh_after = Some(started_at);
        if let Some(highest) = highest_updated_at {
            self.highest_updated_at = Some(
                self.highest_updated_at
                    .map_or(highest, |current| current.max(highest)),
            );
        }
        self.completed_scans = self.completed_scans.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_compact_session_response() {
        let session: DevinSession = serde_json::from_str(
            r#"{
                "session_id":"devin-abc",
                "url":"https://app.devin.ai/sessions/devin-abc",
                "status":"running",
                "status_detail":"waiting_for_approval",
                "tags":["orchestrated"],
                "org_id":"org-abc",
                "created_at":10,
                "updated_at":20,
                "acus_consumed":1.5,
                "pull_requests":[{"pr_url":"https://example.invalid/pr/1","pr_state":"open"}],
                "large_future_field":{"nested":[1,2,3]}
            }"#,
        )
        .unwrap();
        assert_eq!(session.status, DevinSessionStatus::Running);
        assert_eq!(
            session.status_detail,
            Some(DevinSessionStatusDetail::WaitingForApproval)
        );
        assert!(session.status_detail.unwrap().waits_for_user());
        assert_eq!(session.pull_requests.len(), 1);
    }

    #[test]
    fn maps_cloud_session_status_to_worker_state() {
        let mut session = DevinSession {
            status: DevinSessionStatus::Running,
            status_detail: Some(DevinSessionStatusDetail::WaitingForApproval),
            ..DevinSession::default()
        };
        assert_eq!(session.worker_state(), CloudWorkerState::WaitingForApproval);
        session.status = DevinSessionStatus::Exit;
        session.status_detail = Some(DevinSessionStatusDetail::Finished);
        assert_eq!(session.worker_state(), CloudWorkerState::Done);
    }

    #[test]
    fn create_request_omits_unset_fields() {
        let request = CreateSessionRequest::new("fix the tests");
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            serde_json::json!({"prompt":"fix the tests"})
        );
    }

    #[test]
    fn session_secret_debug_redacts_value() {
        let secret = SessionSecret::new("TOKEN", "super-secret");
        let debug = format!("{secret:?}");
        assert!(debug.contains("TOKEN"));
        assert!(!debug.contains("super-secret"));
    }
}

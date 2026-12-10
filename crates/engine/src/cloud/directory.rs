use super::types::{
    CloudWorkerState, DevinSession, DevinSessionStatus, DevinSessionStatusDetail,
    cloud_worker_state,
};
use std::collections::HashMap;
use std::sync::Arc;

const MAX_SESSION_TITLE_BYTES: usize = 4 * 1024;

/// Compact projection of a cloud session retained by the orchestrator.
///
/// The full API object carries account, playbook, usage, child-session, and
/// pull-request fields that a polling loop does not need. The canonical web URL
/// can also be derived from the session id, so it is not duplicated here.
#[derive(Clone, Debug, PartialEq)]
pub struct CloudSessionSummary {
    /// Display title bounded to 4 KiB so hostile or malformed directory
    /// entries cannot make retained fleet memory scale with unbounded titles.
    pub title: Option<Box<str>>,
    pub status: DevinSessionStatus,
    pub status_detail: Option<DevinSessionStatusDetail>,
    pub updated_at: i64,
}

impl CloudSessionSummary {
    pub fn worker_state(&self) -> CloudWorkerState {
        cloud_worker_state(self.status, self.status_detail)
    }

    pub fn is_terminal(&self) -> bool {
        self.status.is_terminal()
    }

    fn matches_session(&self, session: &DevinSession) -> bool {
        self.title.as_deref() == session.title.as_deref().map(bounded_title)
            && self.status == session.status
            && self.status_detail == session.status_detail
            && self.updated_at == session.updated_at
    }
}

impl From<&DevinSession> for CloudSessionSummary {
    fn from(session: &DevinSession) -> Self {
        Self {
            title: session
                .title
                .as_deref()
                .map(|title| bounded_title(title).into()),
            status: session.status,
            status_detail: session.status_detail,
            updated_at: session.updated_at,
        }
    }
}

impl From<DevinSession> for CloudSessionSummary {
    fn from(session: DevinSession) -> Self {
        Self {
            title: session.title.map(bounded_boxed_title),
            status: session.status,
            status_detail: session.status_detail,
            updated_at: session.updated_at,
        }
    }
}

fn bounded_title(title: &str) -> &str {
    if title.len() <= MAX_SESSION_TITLE_BYTES {
        return title;
    }
    let mut end = MAX_SESSION_TITLE_BYTES;
    while end > 0 && !title.is_char_boundary(end) {
        end -= 1;
    }
    &title[..end]
}

fn bounded_boxed_title(mut title: String) -> Box<str> {
    let end = bounded_title(&title).len();
    title.truncate(end);
    title.into_boxed_str()
}

/// Compact session directory maintained from incremental
/// API scans. Archived sessions are evicted because the orchestrator can no
/// longer drive them as workers. Terminal sessions remain visible until the
/// caller acknowledges/removes them, preserving final worker status.
#[derive(Clone, Debug, Default)]
pub struct CloudSessionDirectory {
    sessions: HashMap<Arc<str>, CloudSessionSummary>,
}

impl CloudSessionDirectory {
    /// Upserts one scanned session. This operation is idempotent so callers can
    /// safely use it with overlapping incremental scans.
    pub fn observe(&mut self, session: &DevinSession) -> bool {
        if session.is_archived {
            return self.sessions.remove(session.session_id.as_str()).is_some();
        }
        self.observe_key_changed(session)
            .is_some_and(|(_, changed)| changed)
    }

    /// Observes one borrowed session update and returns the canonical shared
    /// key while it remains active. Reusing the existing key keeps directory
    /// and transcript-cache ownership to one allocation per session.
    pub(crate) fn observe_key(&mut self, session: &DevinSession) -> Option<Arc<str>> {
        self.observe_key_changed(session).map(|(key, _)| key)
    }

    fn observe_key_changed(&mut self, session: &DevinSession) -> Option<(Arc<str>, bool)> {
        if session.is_archived {
            self.sessions.remove(session.session_id.as_str());
            return None;
        }
        if let Some((key, existing)) = self.sessions.get_key_value(session.session_id.as_str()) {
            if existing.matches_session(session) {
                return Some((key.clone(), false));
            }
            let key = key.clone();
            *self
                .sessions
                .get_mut(&*key)
                .expect("existing key checked above") = session.into();
            return Some((key, true));
        }
        let key: Arc<str> = session.session_id.as_str().into();
        self.sessions.insert(key.clone(), session.into());
        Some((key, true))
    }

    /// Observes one owned scanned session and returns the shared key only when
    /// its summary changed. Unchanged overlap pages therefore require no key or
    /// title projection work at all.
    pub(crate) fn observe_scan(&mut self, session: DevinSession) -> Option<Arc<str>> {
        if session.is_archived {
            self.sessions.remove(session.session_id.as_str());
            return None;
        }
        if let Some((key, existing)) = self.sessions.get_key_value(session.session_id.as_str()) {
            if existing.matches_session(&session) {
                return None;
            }
            let key = key.clone();
            *self
                .sessions
                .get_mut(&*key)
                .expect("existing key checked above") = session.into();
            return Some(key);
        }
        let key: Arc<str> = session.session_id.as_str().into();
        self.sessions.insert(key.clone(), session.into());
        Some(key)
    }

    pub fn remove(&mut self, session_id: &str) -> Option<CloudSessionSummary> {
        self.sessions.remove(session_id)
    }

    pub fn get(&self, session_id: &str) -> Option<&CloudSessionSummary> {
        self.sessions.get(session_id)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &CloudSessionSummary)> {
        self.sessions
            .iter()
            .map(|(session_id, summary)| (session_id.as_ref(), summary))
    }

    pub fn len(&self) -> usize {
        self.sessions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_projects_sessions_and_evicts_archived_sessions() {
        let mut directory = CloudSessionDirectory::default();
        let mut session = DevinSession {
            session_id: "devin-one".into(),
            title: Some("fix tests".into()),
            status: DevinSessionStatus::Running,
            updated_at: 10,
            ..DevinSession::default()
        };
        assert!(directory.observe(&session));
        assert!(!directory.observe(&session));
        assert_eq!(directory.len(), 1);
        assert_eq!(
            directory.get("devin-one").unwrap().worker_state(),
            CloudWorkerState::Running
        );

        session.is_archived = true;
        assert!(directory.observe(&session));
        assert!(directory.is_empty());
    }

    #[test]
    fn scan_observation_bounds_retained_titles() {
        let mut directory = CloudSessionDirectory::default();
        let title = format!("{}é", "x".repeat(MAX_SESSION_TITLE_BYTES));
        let session = DevinSession {
            session_id: "devin-one".into(),
            title: Some(title),
            status: DevinSessionStatus::Running,
            updated_at: 10,
            ..DevinSession::default()
        };
        directory.observe_scan(session.clone()).unwrap();
        let retained = directory.get("devin-one").unwrap();
        assert_eq!(
            retained.title.as_deref().map(str::len),
            Some(MAX_SESSION_TITLE_BYTES)
        );
        assert!(directory.observe_scan(session).is_none());
    }

    #[test]
    fn borrowed_observation_reuses_existing_key_allocations() {
        let mut directory = CloudSessionDirectory::default();
        let session = DevinSession {
            session_id: "devin-one".into(),
            ..DevinSession::default()
        };
        let first = directory.observe_key(&session).unwrap();
        let updated = DevinSession {
            updated_at: 2,
            ..session.clone()
        };
        let second = directory.observe_key(&updated).unwrap();
        assert_eq!(first.as_ptr(), second.as_ptr());
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn scan_observation_reuses_existing_key_allocations() {
        let mut directory = CloudSessionDirectory::default();
        let session = DevinSession {
            session_id: "devin-one".into(),
            title: Some("fix tests".into()),
            status: DevinSessionStatus::Running,
            updated_at: 10,
            ..DevinSession::default()
        };
        let key = directory.observe_scan(session.clone()).unwrap();
        assert!(
            directory
                .sessions
                .keys()
                .any(|stored| Arc::ptr_eq(stored, &key))
        );
        assert!(directory.observe_scan(session.clone()).is_none());

        let mut changed = session;
        changed.updated_at = 11;
        let changed_key = directory.observe_scan(changed).unwrap();
        assert!(Arc::ptr_eq(&key, &changed_key));
        assert_eq!(directory.len(), 1);
    }
}

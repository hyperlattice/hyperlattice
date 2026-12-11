use super::types::{
    CloudWorkerState, DevinSession, DevinSessionStatus, DevinSessionStatusDetail,
    cloud_worker_state,
};
use std::collections::HashMap;

/// Compact projection of a cloud session retained by the orchestrator.
///
/// The full API object carries account, playbook, usage, child-session, and
/// pull-request fields that a polling loop does not need. The canonical web URL
/// can also be derived from the session id, so it is not duplicated here.
#[derive(Clone, Debug, PartialEq)]
pub struct CloudSessionSummary {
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
}

impl From<&DevinSession> for CloudSessionSummary {
    fn from(session: &DevinSession) -> Self {
        Self {
            title: session.title.as_deref().map(Into::into),
            status: session.status,
            status_detail: session.status_detail,
            updated_at: session.updated_at,
        }
    }
}

/// Compact session directory maintained from incremental
/// API scans. Archived sessions are evicted because the orchestrator can no
/// longer drive them as workers. Terminal sessions remain visible until the
/// caller acknowledges/removes them, preserving final worker status.
#[derive(Clone, Debug, Default)]
pub struct CloudSessionDirectory {
    sessions: HashMap<Box<str>, CloudSessionSummary>,
}

impl CloudSessionDirectory {
    /// Upserts one scanned session. This operation is idempotent so callers can
    /// safely use it with overlapping incremental scans.
    pub fn observe(&mut self, session: &DevinSession) -> bool {
        if session.is_archived {
            return self.sessions.remove(session.session_id.as_str()).is_some();
        }
        let summary = CloudSessionSummary::from(session);
        match self.sessions.get_mut(session.session_id.as_str()) {
            Some(existing) if *existing == summary => false,
            Some(existing) => {
                *existing = summary;
                true
            }
            None => {
                self.sessions
                    .insert(session.session_id.as_str().into(), summary);
                true
            }
        }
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
}

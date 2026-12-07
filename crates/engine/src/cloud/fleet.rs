use super::acp::{AcpPromptOutcome, AcpSessionEvent};
use super::backend::{CloudFleetSyncOutcome, CloudWorkerSpawn, DevinCloudBackend};
use super::cli::CommandSpec;
use super::client::CloudError;
use super::directory::{CloudSessionDirectory, CloudSessionSummary};
use super::tail::{CloudWorkerCache, CloudWorkerCacheSet, WorkerStatusSnapshot};
use super::types::{DevinSession, SessionsQuery, SessionsSyncState};
use std::ffi::OsStr;

/// Owned cloud-worker fleet driver used by the orchestrator control plane.
///
/// The driver keeps the incremental directory cursor, compact worker projection,
/// and transcript caches together so callers do not have to thread those pieces
/// through every polling tick. API responses that already carry fresh worker
/// metadata (spawn, steer, and terminate) are folded into the local projection
/// immediately instead of waiting for the next directory scan.
pub struct CloudFleetDriver {
    backend: DevinCloudBackend,
    query: SessionsQuery,
    sync_state: SessionsSyncState,
    directory: CloudSessionDirectory,
    caches: CloudWorkerCacheSet,
    max_in_flight: usize,
}

impl CloudFleetDriver {
    pub fn new(backend: DevinCloudBackend, query: SessionsQuery) -> Self {
        Self {
            backend,
            query,
            sync_state: SessionsSyncState::default(),
            directory: CloudSessionDirectory::default(),
            caches: CloudWorkerCacheSet::default(),
            max_in_flight: 8,
        }
    }

    pub fn with_max_in_flight(mut self, max_in_flight: usize) -> Self {
        self.max_in_flight = max_in_flight.max(1);
        self
    }

    pub fn backend(&self) -> &DevinCloudBackend {
        &self.backend
    }

    pub fn directory(&self) -> &CloudSessionDirectory {
        &self.directory
    }

    pub fn worker(&self, session_id: &str) -> Option<&CloudSessionSummary> {
        self.directory.get(session_id)
    }

    pub fn workers(&self) -> impl Iterator<Item = (&str, &CloudSessionSummary)> {
        self.directory.iter()
    }

    pub fn cache(&self, session_id: &str) -> Option<&CloudWorkerCache> {
        self.caches.get(session_id)
    }

    pub fn remove_worker(&mut self, session_id: &str) {
        self.directory.remove(session_id);
        self.caches.remove(session_id);
    }

    /// Spawns a worker and records its initial status locally. The transcript
    /// remains pending until the next `sync`, even if the organization-wide
    /// directory has not yet indexed the new session.
    pub async fn spawn_prompt(
        &mut self,
        prompt: impl Into<String>,
    ) -> Result<CloudWorkerSpawn, CloudError> {
        let spawn = self.backend.spawn_prompt(prompt).await?;
        if let CloudWorkerSpawn::Api(session) = &spawn {
            self.observe_session(session);
        }
        Ok(spawn)
    }

    /// Sends user input to a worker and records the returned status locally.
    pub async fn send_message(
        &mut self,
        session_id: &str,
        message: &str,
    ) -> Result<DevinSession, CloudError> {
        let session = self.backend.send_message(session_id, message).await?;
        self.observe_session(&session);
        Ok(session)
    }

    /// Terminates a worker. Its final transcript remains pending so the next
    /// sync can capture output emitted while the worker was stopping.
    pub async fn terminate_worker(&mut self, session_id: &str) -> Result<DevinSession, CloudError> {
        let session = self.backend.terminate_session(session_id).await?;
        self.observe_session(&session);
        Ok(session)
    }

    /// Archives a worker and evicts it from the local active projection.
    pub async fn archive_worker(&mut self, session_id: &str) -> Result<DevinSession, CloudError> {
        let session = self.backend.archive_session(session_id).await?;
        self.observe_session(&session);
        Ok(session)
    }

    pub async fn unarchive_worker(&mut self, session_id: &str) -> Result<DevinSession, CloudError> {
        let session = self.backend.unarchive_session(session_id).await?;
        self.observe_session(&session);
        Ok(session)
    }

    pub async fn append_worker_tags(
        &self,
        session_id: &str,
        tags: &[String],
    ) -> Result<Vec<String>, CloudError> {
        self.backend.append_session_tags(session_id, tags).await
    }

    pub async fn replace_worker_tags(
        &self,
        session_id: &str,
        tags: &[String],
    ) -> Result<Vec<String>, CloudError> {
        self.backend.replace_session_tags(session_id, tags).await
    }

    /// Runs prompts over the backend's multiplexed streaming transport and
    /// returns their first-turn outcomes. Streamed events remain tagged by
    /// worker session id so orchestration code can project them without a
    /// per-worker polling loop.
    pub async fn stream_prompt_batch<F>(
        &self,
        prompts: Vec<String>,
        on_event: F,
    ) -> Result<Vec<AcpPromptOutcome>, CloudError>
    where
        F: FnMut(AcpSessionEvent) + Send + 'static,
    {
        self.backend.stream_prompt_batch(prompts, on_event).await
    }

    /// Reattaches existing workers through the streaming transport without
    /// replaying transcript history.
    pub async fn stream_resumed_sessions<F>(
        &self,
        session_ids: Vec<String>,
        on_event: F,
    ) -> Result<Vec<AcpPromptOutcome>, CloudError>
    where
        F: FnMut(AcpSessionEvent) + Send + 'static,
    {
        self.backend
            .stream_resumed_sessions(session_ids, on_event)
            .await
    }

    /// Performs one incremental fleet synchronization tick.
    pub async fn sync(&mut self) -> Result<CloudFleetSyncOutcome, CloudError> {
        self.backend
            .sync_fleet(
                &self.query,
                &mut self.sync_state,
                &mut self.directory,
                &mut self.caches,
                self.max_in_flight,
            )
            .await
    }

    pub fn attach_command(&self, session_id_or_url: impl AsRef<OsStr>) -> CommandSpec {
        self.backend.attach_command(session_id_or_url)
    }

    pub fn ssh_command<I, S>(
        &self,
        session_id_or_url: impl AsRef<OsStr>,
        extra_args: I,
    ) -> CommandSpec
    where
        I: IntoIterator<Item = S>,
        S: Into<std::ffi::OsString>,
    {
        self.backend.ssh_command(session_id_or_url, extra_args)
    }

    fn observe_session(&mut self, session: &DevinSession) {
        if session.is_archived {
            self.remove_worker(&session.session_id);
            return;
        }
        let snapshot = WorkerStatusSnapshot::from(session);
        self.directory.observe(session);
        self.caches
            .ensure(&session.session_id)
            .begin_session_sync(snapshot);
    }
}

use super::acp::{
    AcpCancellationOutcome, AcpPromptOutcome, AcpPromptSubmission, AcpSessionEvent,
    AcpSessionStatusOutcome, DevinAcpClient,
};
use super::cli::{
    CliSpawnResult, CloudCliPrompt, CloudCliSpawnOptions, CommandSpec, DevinCloudCli,
    InteractiveCommandOutcome,
};
use super::client::{CloudError, DevinCloudApi, SessionsSyncStats, WorkerPollOutcome};
use super::directory::CloudSessionDirectory;
use super::tail::{CloudWorkerCache, CloudWorkerCacheSet, WorkerStatusSnapshot};
use super::types::{CreateSessionRequest, DevinSession, SessionsQuery, SessionsSyncState};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::sync::Arc;

/// Cohesive Devin Cloud worker backend used by the orchestrator. API transport
/// is preferred because it returns structured metadata; the CLI transport is
/// retained for installations that only have CLI authentication.
#[derive(Clone, Debug)]
pub struct DevinCloudBackend {
    api: Option<DevinCloudApi>,
    cli: DevinCloudCli,
    acp: Option<DevinAcpClient>,
}

impl Default for DevinCloudBackend {
    fn default() -> Self {
        Self::from_env()
    }
}

impl DevinCloudBackend {
    pub fn new(api: Option<DevinCloudApi>, cli: DevinCloudCli) -> Self {
        Self {
            api,
            cli,
            acp: None,
        }
    }

    pub fn from_env() -> Self {
        Self::new(DevinCloudApi::from_env().ok(), DevinCloudCli::default())
            .with_acp(DevinAcpClient::from_env().ok())
    }

    pub fn with_acp(mut self, acp: Option<DevinAcpClient>) -> Self {
        self.acp = acp;
        self
    }

    pub fn api(&self) -> Option<&DevinCloudApi> {
        self.api.as_ref()
    }

    pub fn cli(&self) -> &DevinCloudCli {
        &self.cli
    }

    pub fn acp(&self) -> Option<&DevinAcpClient> {
        self.acp.as_ref()
    }

    /// Spawns through the API when configured, otherwise through the CLI. The
    /// returned variant tells the orchestrator which metadata guarantees exist.
    pub async fn spawn_prompt(
        &self,
        prompt: impl Into<String>,
    ) -> Result<CloudWorkerSpawn, CloudError> {
        let prompt = prompt.into();
        if let Some(api) = &self.api {
            return api
                .create_session(&CreateSessionRequest::new(prompt))
                .await
                .map(|session| CloudWorkerSpawn::Api(Box::new(session)));
        }
        self.cli
            .spawn(&CloudCliSpawnOptions {
                prompt: CloudCliPrompt::Inline(prompt),
                ..CloudCliSpawnOptions::default()
            })
            .await
            .map(CloudWorkerSpawn::Cli)
    }

    pub async fn spawn_api(
        &self,
        request: &CreateSessionRequest,
    ) -> Result<DevinSession, CloudError> {
        self.api
            .as_ref()
            .ok_or(CloudError::InvalidConfiguration(
                "Devin API is not configured",
            ))?
            .create_session(request)
            .await
    }

    pub async fn spawn_cli(
        &self,
        options: &CloudCliSpawnOptions,
    ) -> Result<CliSpawnResult, CloudError> {
        self.cli.spawn(options).await
    }

    /// Runs a batch of prompts over the multiplexed ACP streaming transport.
    /// Unlike `spawn_prompt`, this waits for each first turn to reach idle and
    /// returns streamed turn outcomes rather than REST session metadata.
    pub async fn stream_prompt_batch<F>(
        &self,
        prompts: Vec<String>,
        on_event: F,
    ) -> Result<Vec<AcpPromptOutcome>, CloudError>
    where
        F: FnMut(AcpSessionEvent) + Send + 'static,
    {
        self.acp
            .as_ref()
            .ok_or(CloudError::InvalidConfiguration(
                "Devin ACP streaming is not configured",
            ))?
            .stream_prompt_batch(prompts, on_event)
            .await
    }

    /// Resumes workers, sends one follow-up prompt to each, and multiplexes
    /// the resulting turns over one streaming connection.
    pub async fn stream_steered_prompts<F>(
        &self,
        prompts: Vec<(String, String)>,
        on_event: F,
    ) -> Result<Vec<AcpPromptOutcome>, CloudError>
    where
        F: FnMut(AcpSessionEvent) + Send + 'static,
    {
        self.acp
            .as_ref()
            .ok_or(CloudError::InvalidConfiguration(
                "Devin ACP streaming is not configured",
            ))?
            .stream_steered_prompts(prompts, on_event)
            .await
    }

    /// Steers workers with optional prompt idempotency keys for safe
    /// caller-controlled retry after an uncertain transport failure.
    pub async fn stream_steered_prompt_submissions<F>(
        &self,
        prompts: Vec<(String, AcpPromptSubmission)>,
        on_event: F,
    ) -> Result<Vec<AcpPromptOutcome>, CloudError>
    where
        F: FnMut(AcpSessionEvent) + Send + 'static,
    {
        self.acp
            .as_ref()
            .ok_or(CloudError::InvalidConfiguration(
                "Devin ACP streaming is not configured",
            ))?
            .stream_steered_prompt_submissions(prompts, on_event)
            .await
    }

    /// Checks worker liveness and foreground state over one streaming
    /// connection without resuming the sessions or replaying transcripts.
    pub async fn stream_session_statuses(
        &self,
        session_ids: Vec<String>,
    ) -> Result<Vec<AcpSessionStatusOutcome>, CloudError> {
        self.acp
            .as_ref()
            .ok_or(CloudError::InvalidConfiguration(
                "Devin ACP streaming is not configured",
            ))?
            .stream_session_statuses(session_ids)
            .await
    }

    /// Resumes existing workers over the streaming transport and sends each a
    /// foreground-work cancellation notification.
    pub async fn cancel_active_sessions(
        &self,
        session_ids: Vec<String>,
    ) -> Result<Vec<AcpCancellationOutcome>, CloudError> {
        self.acp
            .as_ref()
            .ok_or(CloudError::InvalidConfiguration(
                "Devin ACP streaming is not configured",
            ))?
            .cancel_active_sessions(session_ids)
            .await
    }

    /// Reattaches existing workers through `session/resume` without replaying
    /// their transcripts.
    pub async fn stream_resumed_sessions<F>(
        &self,
        session_ids: Vec<String>,
        on_event: F,
    ) -> Result<Vec<AcpPromptOutcome>, CloudError>
    where
        F: FnMut(AcpSessionEvent) + Send + 'static,
    {
        self.acp
            .as_ref()
            .ok_or(CloudError::InvalidConfiguration(
                "Devin ACP streaming is not configured",
            ))?
            .stream_resumed_sessions(session_ids, on_event)
            .await
    }

    pub async fn send_message(
        &self,
        session_id: &str,
        message: &str,
    ) -> Result<DevinSession, CloudError> {
        self.api
            .as_ref()
            .ok_or(CloudError::InvalidConfiguration(
                "Devin API is not configured",
            ))?
            .send_message(session_id, message)
            .await
    }

    pub async fn terminate_session(&self, session_id: &str) -> Result<DevinSession, CloudError> {
        self.api
            .as_ref()
            .ok_or(CloudError::InvalidConfiguration(
                "Devin API is not configured",
            ))?
            .terminate_session(session_id)
            .await
    }

    pub async fn archive_session(&self, session_id: &str) -> Result<DevinSession, CloudError> {
        self.api
            .as_ref()
            .ok_or(CloudError::InvalidConfiguration(
                "Devin API is not configured",
            ))?
            .archive_session(session_id)
            .await
    }

    pub async fn unarchive_session(&self, session_id: &str) -> Result<DevinSession, CloudError> {
        self.api
            .as_ref()
            .ok_or(CloudError::InvalidConfiguration(
                "Devin API is not configured",
            ))?
            .unarchive_session(session_id)
            .await
    }

    pub async fn append_session_tags(
        &self,
        session_id: &str,
        tags: &[String],
    ) -> Result<Vec<String>, CloudError> {
        self.api
            .as_ref()
            .ok_or(CloudError::InvalidConfiguration(
                "Devin API is not configured",
            ))?
            .append_session_tags(session_id, tags)
            .await
    }

    pub async fn replace_session_tags(
        &self,
        session_id: &str,
        tags: &[String],
    ) -> Result<Vec<String>, CloudError> {
        self.api
            .as_ref()
            .ok_or(CloudError::InvalidConfiguration(
                "Devin API is not configured",
            ))?
            .replace_session_tags(session_id, tags)
            .await
    }

    /// Incrementally scans the cloud session directory into the compact worker
    /// projection. This is the multi-worker counterpart of `poll_worker_tail`:
    /// after the first backfill it only asks the API for sessions changed since
    /// the previous successful scan (plus a small correctness overlap). Prefer
    /// immutable server-side filters and client-side worker selection for
    /// mutable properties. Startup scans only non-archived workers; later
    /// unfiltered incremental scans preserve archive tombstones for eviction.
    pub async fn scan_session_directory(
        &self,
        query: &SessionsQuery,
        state: &mut SessionsSyncState,
        directory: &mut CloudSessionDirectory,
    ) -> Result<SessionsSyncStats, CloudError> {
        self.scan_session_directory_matching(query, state, directory, |_| true)
            .await
    }

    /// Same as `scan_session_directory`, with an additional client-side worker
    /// predicate. Unlike mutable server-side filters, sessions that stop
    /// matching this predicate are evicted when their update is scanned.
    pub async fn scan_session_directory_matching<F>(
        &self,
        query: &SessionsQuery,
        state: &mut SessionsSyncState,
        directory: &mut CloudSessionDirectory,
        mut include: F,
    ) -> Result<SessionsSyncStats, CloudError>
    where
        F: FnMut(&DevinSession) -> bool,
    {
        self.api
            .as_ref()
            .ok_or(CloudError::InvalidConfiguration(
                "Devin API is not configured",
            ))?
            .scan_changed_sessions(&directory_scan_query(query, state), state, |session| {
                if include(&session) {
                    directory.observe(&session);
                } else {
                    directory.remove(&session.session_id);
                }
            })
            .await
    }

    pub async fn poll_worker_tail(
        &self,
        session_id: &str,
        cache: &mut CloudWorkerCache,
    ) -> Result<WorkerPollOutcome, CloudError> {
        self.api
            .as_ref()
            .ok_or(CloudError::InvalidConfiguration(
                "Devin API is not configured",
            ))?
            .poll_worker_tail(session_id, cache)
            .await
    }

    /// Synchronizes a fleet using one incremental directory scan plus transcript
    /// syncs only for workers whose compact status fingerprint changed. This
    /// avoids the naive pattern of one status request per worker on every tick.
    /// Transcript requests are bounded by `max_in_flight`.
    pub async fn sync_fleet(
        &self,
        query: &SessionsQuery,
        state: &mut SessionsSyncState,
        directory: &mut CloudSessionDirectory,
        caches: &mut CloudWorkerCacheSet,
        max_in_flight: usize,
    ) -> Result<CloudFleetSyncOutcome, CloudError> {
        self.sync_fleet_matching(query, state, directory, caches, max_in_flight, |_| true)
            .await
    }

    /// `sync_fleet` with client-side worker selection. Use broad immutable
    /// server-side filters in `query` and mutable worker selection here. The
    /// archive filter is managed internally: startup scans only non-archived
    /// workers, while later unfiltered incremental scans can observe archival
    /// transitions and evict those workers.
    pub async fn sync_fleet_matching<F>(
        &self,
        query: &SessionsQuery,
        state: &mut SessionsSyncState,
        directory: &mut CloudSessionDirectory,
        caches: &mut CloudWorkerCacheSet,
        max_in_flight: usize,
        mut include: F,
    ) -> Result<CloudFleetSyncOutcome, CloudError>
    where
        F: FnMut(&DevinSession) -> bool,
    {
        let api = self.api.as_ref().ok_or(CloudError::InvalidConfiguration(
            "Devin API is not configured",
        ))?;
        let scan_query = directory_scan_query(query, state);
        let mut changed_order = Vec::new();
        let mut changed = HashMap::new();
        let directory_stats = api
            .scan_changed_sessions(&scan_query, state, |session| {
                if include(&session) && !session.is_archived {
                    if directory.observe(&session) {
                        let snapshot = WorkerStatusSnapshot::from(&session);
                        let session_id: Arc<str> = session.session_id.into();
                        caches
                            .ensure_shared(session_id.clone())
                            .begin_session_sync(snapshot);
                        if !changed.contains_key(&session_id) {
                            changed_order.push(session_id.clone());
                        }
                        changed.insert(session_id, snapshot);
                    }
                } else {
                    directory.remove(&session.session_id);
                    caches.remove(&session.session_id);
                    changed.remove(session.session_id.as_str());
                }
            })
            .await?;
        let changed = changed_order
            .into_iter()
            .filter_map(|session_id| {
                changed
                    .remove(&*session_id)
                    .map(|snapshot| (session_id, snapshot))
            })
            .collect();

        let transcripts = api
            .sync_workers_tail_snapshots(caches.targets_for_changed(changed), max_in_flight)
            .await;
        Ok(CloudFleetSyncOutcome {
            directory: directory_stats,
            transcripts,
        })
    }

    /// Polls several cloud workers with bounded concurrency using the same
    /// incremental cache discipline as single-worker polling.
    pub async fn poll_workers_tail<'a, I, S>(
        &self,
        workers: I,
        max_in_flight: usize,
    ) -> Result<Vec<(String, Result<WorkerPollOutcome, CloudError>)>, CloudError>
    where
        I: IntoIterator<Item = (S, &'a mut CloudWorkerCache)>,
        S: AsRef<str>,
    {
        Ok(self
            .api
            .as_ref()
            .ok_or(CloudError::InvalidConfiguration(
                "Devin API is not configured",
            ))?
            .poll_workers_tail(workers, max_in_flight)
            .await)
    }

    /// Runs the native cloud attach handoff interactively.
    pub async fn attach_session(
        &self,
        session_id_or_url: impl AsRef<OsStr>,
    ) -> Result<InteractiveCommandOutcome, CloudError> {
        let command = self.attach_command(session_id_or_url);
        self.cli.run_interactive(&command).await
    }

    /// Runs the optional ssh handoff interactively.
    pub async fn ssh_session<I, S>(
        &self,
        session_id_or_url: impl AsRef<OsStr>,
        extra_args: I,
    ) -> Result<InteractiveCommandOutcome, CloudError>
    where
        I: IntoIterator<Item = S>,
        S: Into<std::ffi::OsString>,
    {
        let command = self.ssh_command(session_id_or_url, extra_args);
        self.cli.run_interactive(&command).await
    }

    pub fn attach_command(&self, session_id_or_url: impl AsRef<OsStr>) -> CommandSpec {
        self.cli.attach_command(session_id_or_url)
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
        self.cli.ssh_command(session_id_or_url, extra_args)
    }
}

fn directory_scan_query(query: &SessionsQuery, state: &SessionsSyncState) -> SessionsQuery {
    let mut query = query.clone();
    query.is_archived = state.is_initial().then_some(false);
    query
}

#[derive(Clone, Debug, PartialEq)]
pub struct CloudFleetSyncOutcome {
    pub directory: SessionsSyncStats,
    pub transcripts: Vec<(String, Result<WorkerPollOutcome, CloudError>)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CloudWorkerSpawn {
    Api(Box<DevinSession>),
    Cli(CliSpawnResult),
}

impl CloudWorkerSpawn {
    pub fn session_id(&self) -> Option<&str> {
        match self {
            Self::Api(session) => Some(session.session_id.as_str()),
            Self::Cli(result) => result.session_id.as_deref(),
        }
    }

    pub fn url(&self) -> Option<&str> {
        match self {
            Self::Api(session) => (!session.url.is_empty()).then_some(session.url.as_str()),
            Self::Cli(result) => result.url.as_deref(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_spawn_metadata_across_transports() {
        let api = CloudWorkerSpawn::Api(Box::new(DevinSession {
            session_id: "devin-api".into(),
            url: "https://app.devin.ai/sessions/devin-api".into(),
            ..DevinSession::default()
        }));
        assert_eq!(api.session_id(), Some("devin-api"));
        assert_eq!(api.url(), Some("https://app.devin.ai/sessions/devin-api"));
        let cli = CloudWorkerSpawn::Cli(CliSpawnResult {
            stdout: String::new(),
            stderr: String::new(),
            session_id: Some("devin-cli".into()),
            url: None,
        });
        assert_eq!(cli.session_id(), Some("devin-cli"));
        assert_eq!(cli.url(), None);
    }
}

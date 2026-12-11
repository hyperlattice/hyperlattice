use super::acp::{
    AcpCancellationOutcome, AcpPromptOutcome, AcpPromptSubmission, AcpSessionEvent,
    AcpSessionStatusOutcome, AcpStreamEvent, AcpStreamState,
};
use super::backend::{CloudFleetSyncOutcome, CloudWorkerSpawn, DevinCloudBackend};
#[cfg(test)]
use super::cli::DevinCloudCli;
use super::cli::{CliSpawnResult, CloudCliSpawnOptions, CommandSpec, InteractiveCommandOutcome};
use super::client::CloudError;
use super::directory::{CloudSessionDirectory, CloudSessionSummary};
use super::tail::{CloudWorkerCache, CloudWorkerCacheSet, MessageTail, WorkerStatusSnapshot};
use super::types::{
    CreateSessionRequest, DevinSession, MessageSource, SessionsQuery, SessionsSyncState,
};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum StreamMessageKind {
    AgentMessage,
    AgentThought,
    UserMessage,
}

impl StreamMessageKind {
    fn key_prefix(self) -> char {
        match self {
            Self::AgentMessage => 'a',
            Self::AgentThought => 't',
            Self::UserMessage => 'u',
        }
    }
}

/// Live streams do not paginate overlapping transcript pages. Their seen ring
/// only suppresses recently evicted chunk IDs. One ring slot per retained row
/// avoids aging those IDs out during a full-tail eviction batch.
const STREAM_SEEN_IDS: usize = 128;

/// Live streaming output projection.
///
/// ACP chunks and snapshots both mutate one service-provided message id, so the
/// cache stores live messages directly instead of staging a second copy in an
/// assembly buffer. This keeps partial output visible while a turn is running,
/// lets snapshots repair evicted prefixes, and bounds memory in one place.
struct CloudStreamProjection {
    caches: CloudWorkerCacheSet,
    usage: HashMap<Arc<str>, CloudWorkerUsage>,
    key_scratch: String,
}

fn ingest_streamed_event(
    event: &AcpSessionEvent,
    caches: &mut CloudWorkerCacheSet,
    key_scratch: &mut String,
) {
    match &event.event {
        AcpStreamEvent::AgentText { message_id, text } => append_streamed_message(
            caches,
            key_scratch,
            &event.session_id,
            StreamMessageKind::AgentMessage,
            message_id,
            text,
            MessageSource::Devin,
        ),
        AcpStreamEvent::AgentThought { message_id, text } => append_streamed_message(
            caches,
            key_scratch,
            &event.session_id,
            StreamMessageKind::AgentThought,
            message_id,
            text,
            MessageSource::Devin,
        ),
        AcpStreamEvent::UserText { message_id, text } => append_streamed_message(
            caches,
            key_scratch,
            &event.session_id,
            StreamMessageKind::UserMessage,
            message_id,
            text,
            MessageSource::User,
        ),
        AcpStreamEvent::AgentMessageSnapshot { message_id, text } => replace_streamed_message(
            caches,
            key_scratch,
            &event.session_id,
            StreamMessageKind::AgentMessage,
            message_id,
            text,
            MessageSource::Devin,
        ),
        AcpStreamEvent::AgentThoughtSnapshot { message_id, text } => replace_streamed_message(
            caches,
            key_scratch,
            &event.session_id,
            StreamMessageKind::AgentThought,
            message_id,
            text,
            MessageSource::Devin,
        ),
        AcpStreamEvent::UserMessageSnapshot { message_id, text } => replace_streamed_message(
            caches,
            key_scratch,
            &event.session_id,
            StreamMessageKind::UserMessage,
            message_id,
            text,
            MessageSource::User,
        ),
        AcpStreamEvent::State(AcpStreamState::Idle { .. }) => {
            if let Some(cache) = caches.get_mut(&event.session_id) {
                cache.tail_mut().compact_inactive();
            }
        }
        AcpStreamEvent::Usage(_) | AcpStreamEvent::State(_) => {}
    }
}

fn record_streamed_usage(event: &AcpSessionEvent, usage: &mut HashMap<Arc<str>, CloudWorkerUsage>) {
    let AcpStreamEvent::Usage(update) = &event.event else {
        return;
    };
    if !usage.contains_key(&*event.session_id) {
        usage.insert(event.session_id.clone(), CloudWorkerUsage::default());
    }
    let snapshot = usage
        .get_mut(&*event.session_id)
        .expect("usage entry inserted above");
    if let Some(used) = update.used {
        snapshot.context_used = used;
    }
    if let Some(size) = update.size {
        snapshot.context_size = size;
    }
    snapshot.updated_at = unix_timestamp_now();
    match &update.cost {
        crate::cloud::acp::AcpStreamUsageCost::Unchanged => {}
        crate::cloud::acp::AcpStreamUsageCost::Cleared => snapshot.cost = None,
        crate::cloud::acp::AcpStreamUsageCost::Amount { amount, currency } => {
            if let Some(existing) = &mut snapshot.cost
                && existing.currency == *currency
            {
                existing.amount = *amount;
            } else {
                snapshot.cost = Some(CloudUsageCost {
                    amount: *amount,
                    currency: currency.clone(),
                });
            }
        }
    }
}

fn new_stream_cache() -> CloudWorkerCache {
    CloudWorkerCache::new(MessageTail::default().with_eviction_ring(STREAM_SEEN_IDS))
}

fn append_streamed_message(
    caches: &mut CloudWorkerCacheSet,
    key_scratch: &mut String,
    session_id: &Arc<str>,
    kind: StreamMessageKind,
    message_id: &str,
    text: &str,
    source: MessageSource,
) {
    if text.is_empty() {
        return;
    }
    let event_id = write_streamed_event_id(key_scratch, kind, message_id);
    caches
        .ensure_shared_with(session_id, new_stream_cache)
        .tail_mut()
        .append_live(event_id, source, text, unix_timestamp_now());
}

fn replace_streamed_message(
    caches: &mut CloudWorkerCacheSet,
    key_scratch: &mut String,
    session_id: &Arc<str>,
    kind: StreamMessageKind,
    message_id: &str,
    text: &str,
    source: MessageSource,
) {
    let event_id = write_streamed_event_id(key_scratch, kind, message_id);
    caches
        .ensure_shared_with(session_id, new_stream_cache)
        .tail_mut()
        .replace_live(event_id, source, text, unix_timestamp_now());
}

fn write_streamed_event_id<'a>(
    scratch: &'a mut String,
    kind: StreamMessageKind,
    message_id: &str,
) -> &'a str {
    scratch.clear();
    scratch.push(kind.key_prefix());
    scratch.push(':');
    scratch.push_str(message_id);
    scratch
}

struct CacheRestoreGuard<'a> {
    target: &'a mut CloudWorkerCacheSet,
    usage_target: &'a mut HashMap<Arc<str>, CloudWorkerUsage>,
    projection: Arc<Mutex<CloudStreamProjection>>,
}

impl Drop for CacheRestoreGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut projection) = self.projection.lock() {
            *self.target = std::mem::take(&mut projection.caches);
            *self.usage_target = std::mem::take(&mut projection.usage);
        }
    }
}

fn unix_timestamp_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs().min(i64::MAX as u64) as i64)
        .unwrap_or(0)
}

/// Latest foreground context and cumulative cost observed for a worker over
/// the streaming transport.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CloudWorkerUsage {
    pub context_used: u64,
    pub context_size: u64,
    pub cost: Option<CloudUsageCost>,
    pub updated_at: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CloudUsageCost {
    pub amount: f64,
    pub currency: String,
}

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
    stream_caches: CloudWorkerCacheSet,
    usage: HashMap<Arc<str>, CloudWorkerUsage>,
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
            stream_caches: CloudWorkerCacheSet::default(),
            usage: HashMap::new(),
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

    /// Returns the bounded live-stream output cache for a worker. This cache is
    /// deliberately separate from the REST transcript cache because ACP message
    /// ids are not guaranteed to be interchangeable with REST event ids.
    pub fn stream_cache(&self, session_id: &str) -> Option<&CloudWorkerCache> {
        self.stream_caches.get(session_id)
    }

    /// Returns the latest streaming context/cost usage observed for a worker.
    pub fn worker_usage(&self, session_id: &str) -> Option<&CloudWorkerUsage> {
        self.usage.get(session_id)
    }

    pub fn remove_worker(&mut self, session_id: &str) {
        self.directory.remove(session_id);
        self.caches.remove(session_id);
        self.stream_caches.remove(session_id);
        self.usage.remove(session_id);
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

    /// Spawns through the API with the full session-configuration surface and
    /// records the returned status locally. This is the fleet-owned equivalent
    /// of calling `backend().spawn_api`, with the projection update included.
    pub async fn spawn_api_request(
        &mut self,
        request: &CreateSessionRequest,
    ) -> Result<DevinSession, CloudError> {
        let session = self.backend.spawn_api(request).await?;
        self.observe_session(&session);
        Ok(session)
    }

    /// Spawns through CLI authentication with explicit model, permission,
    /// prompt-file, trust, and working-directory options. Structured status is
    /// picked up by the next fleet sync because CLI output does not include it.
    pub async fn spawn_cli_with_options(
        &mut self,
        options: &CloudCliSpawnOptions,
    ) -> Result<CliSpawnResult, CloudError> {
        self.backend.spawn_cli(options).await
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
    /// returns their first-turn outcomes. Streamed chunks are coalesced by ACP
    /// message id into a bounded live-output cache that stays separate from the
    /// authoritative REST transcript cache, since the two transports do not
    /// guarantee interchangeable event ids or a shared ordering primitive.
    pub async fn stream_prompt_batch<F>(
        &mut self,
        prompts: Vec<String>,
        mut on_event: F,
    ) -> Result<Vec<AcpPromptOutcome>, CloudError>
    where
        F: FnMut(AcpSessionEvent) + Send + 'static,
    {
        let backend = &self.backend;
        let projection = Arc::new(Mutex::new(CloudStreamProjection {
            caches: std::mem::take(&mut self.stream_caches),
            usage: std::mem::take(&mut self.usage),
            key_scratch: String::new(),
        }));
        let callback_projection = Arc::clone(&projection);
        let restore_caches = CacheRestoreGuard {
            target: &mut self.stream_caches,
            usage_target: &mut self.usage,
            projection: Arc::clone(&projection),
        };
        let result = backend
            .stream_prompt_batch(prompts, move |event| {
                if let Ok(mut projection) = callback_projection.lock() {
                    let projection = &mut *projection;
                    ingest_streamed_event(
                        &event,
                        &mut projection.caches,
                        &mut projection.key_scratch,
                    );
                    record_streamed_usage(&event, &mut projection.usage);
                }
                on_event(event);
            })
            .await;
        drop(restore_caches);
        result
    }

    /// Resumes workers, sends one follow-up prompt to each, and folds streamed
    /// output into bounded worker tails while multiplexing all turns on one
    /// streaming connection.
    pub async fn stream_steered_prompts<F>(
        &mut self,
        prompts: Vec<(String, String)>,
        on_event: F,
    ) -> Result<Vec<AcpPromptOutcome>, CloudError>
    where
        F: FnMut(AcpSessionEvent) + Send + 'static,
    {
        self.stream_steered_prompt_submissions(
            prompts
                .into_iter()
                .map(|(session_id, prompt)| (session_id, AcpPromptSubmission::new(prompt)))
                .collect(),
            on_event,
        )
        .await
    }

    /// Steers workers with optional prompt idempotency keys while folding
    /// output into bounded live-output caches.
    pub async fn stream_steered_prompt_submissions<F>(
        &mut self,
        prompts: Vec<(String, AcpPromptSubmission)>,
        mut on_event: F,
    ) -> Result<Vec<AcpPromptOutcome>, CloudError>
    where
        F: FnMut(AcpSessionEvent) + Send + 'static,
    {
        let backend = &self.backend;
        let projection = Arc::new(Mutex::new(CloudStreamProjection {
            caches: std::mem::take(&mut self.stream_caches),
            usage: std::mem::take(&mut self.usage),
            key_scratch: String::new(),
        }));
        let callback_projection = Arc::clone(&projection);
        let restore_caches = CacheRestoreGuard {
            target: &mut self.stream_caches,
            usage_target: &mut self.usage,
            projection: Arc::clone(&projection),
        };
        let result = backend
            .stream_steered_prompt_submissions(prompts, move |event| {
                if let Ok(mut projection) = callback_projection.lock() {
                    let projection = &mut *projection;
                    ingest_streamed_event(
                        &event,
                        &mut projection.caches,
                        &mut projection.key_scratch,
                    );
                    record_streamed_usage(&event, &mut projection.usage);
                }
                on_event(event);
            })
            .await;
        drop(restore_caches);
        result
    }

    /// Reattaches existing workers through the streaming transport without
    /// replaying transcript history. New streamed output is folded into the
    /// bounded live-output cache without disturbing REST transcript cursors.
    pub async fn stream_resumed_sessions<F>(
        &mut self,
        session_ids: Vec<String>,
        mut on_event: F,
    ) -> Result<Vec<AcpPromptOutcome>, CloudError>
    where
        F: FnMut(AcpSessionEvent) + Send + 'static,
    {
        let backend = &self.backend;
        let projection = Arc::new(Mutex::new(CloudStreamProjection {
            caches: std::mem::take(&mut self.stream_caches),
            usage: std::mem::take(&mut self.usage),
            key_scratch: String::new(),
        }));
        let callback_projection = Arc::clone(&projection);
        let restore_caches = CacheRestoreGuard {
            target: &mut self.stream_caches,
            usage_target: &mut self.usage,
            projection: Arc::clone(&projection),
        };
        let result = backend
            .stream_resumed_sessions(session_ids, move |event| {
                if let Ok(mut projection) = callback_projection.lock() {
                    let projection = &mut *projection;
                    ingest_streamed_event(
                        &event,
                        &mut projection.caches,
                        &mut projection.key_scratch,
                    );
                    record_streamed_usage(&event, &mut projection.usage);
                }
                on_event(event);
            })
            .await;
        drop(restore_caches);
        result
    }

    /// Checks worker liveness and foreground state over one streaming
    /// connection without resuming sessions or replaying transcripts.
    pub async fn stream_worker_statuses(
        &self,
        session_ids: Vec<String>,
    ) -> Result<Vec<AcpSessionStatusOutcome>, CloudError> {
        self.backend.stream_session_statuses(session_ids).await
    }

    /// Cancels current foreground work on existing workers through the
    /// streaming transport. This does not terminate or archive the sessions;
    /// cancellation completion is reported through subsequent stream updates.
    pub async fn cancel_active_workers(
        &mut self,
        session_ids: Vec<String>,
    ) -> Result<Vec<AcpCancellationOutcome>, CloudError> {
        self.backend.cancel_active_sessions(session_ids).await
    }

    /// Performs one incremental fleet synchronization tick.
    pub async fn sync(&mut self) -> Result<CloudFleetSyncOutcome, CloudError> {
        let mut externally_removed = Vec::new();
        let outcome = self
            .backend
            .sync_fleet_matching(
                &self.query,
                &mut self.sync_state,
                &mut self.directory,
                &mut self.caches,
                self.max_in_flight,
                |session| {
                    if session.is_archived {
                        externally_removed.push(session.session_id.clone());
                    }
                    true
                },
            )
            .await?;
        for session_id in externally_removed {
            self.stream_caches.remove(&session_id);
            self.usage.remove(session_id.as_str());
        }
        Ok(outcome)
    }

    /// Attaches to the worker's native cloud CLI, then performs an incremental
    /// reconciliation sync when the handoff exits. The attach process inherits
    /// the terminal directly, so interactive output is never buffered in the
    /// orchestrator merely to be discarded.
    pub async fn attach_worker(
        &mut self,
        session_id_or_url: impl AsRef<OsStr>,
    ) -> Result<InteractiveCommandOutcome, CloudError> {
        let outcome = self.backend.attach_session(session_id_or_url).await?;
        self.sync().await?;
        Ok(outcome)
    }

    /// Runs the optional ssh handoff interactively.
    pub async fn ssh_worker<I, S>(
        &self,
        session_id_or_url: impl AsRef<OsStr>,
        extra_args: I,
    ) -> Result<InteractiveCommandOutcome, CloudError>
    where
        I: IntoIterator<Item = S>,
        S: Into<std::ffi::OsString>,
    {
        self.backend
            .ssh_session(session_id_or_url, extra_args)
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
        if let Some(session_id) = self.directory.observe_key(session) {
            self.caches
                .ensure_shared(&session_id)
                .begin_session_sync(snapshot);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn direct_session_observation_shares_directory_and_cache_keys() {
        let mut driver = CloudFleetDriver::new(
            DevinCloudBackend::new(None, DevinCloudCli::new("devin")),
            SessionsQuery::default(),
        );
        driver.observe_session(&DevinSession {
            session_id: "devin-one".into(),
            ..DevinSession::default()
        });
        let directory_key = driver.workers().next().unwrap().0.as_ptr();
        let cache_key = driver
            .caches
            .targets_for_changed(Vec::new())
            .pop()
            .unwrap()
            .0;
        assert_eq!(cache_key.as_ptr(), directory_key);
    }

    #[test]
    fn streamed_event_keys_do_not_truncate_long_ids_into_collisions() {
        let mut scratch = String::new();
        let prefix = "m".repeat(300);
        let first = write_streamed_event_id(
            &mut scratch,
            StreamMessageKind::AgentMessage,
            &format!("{prefix}-one"),
        )
        .to_owned();
        let second = write_streamed_event_id(
            &mut scratch,
            StreamMessageKind::AgentMessage,
            &format!("{prefix}-two"),
        );
        assert_ne!(first, second);
        assert!(!first.contains("devin-one"));
        assert_eq!(first.len(), prefix.len() + 6);
    }

    #[test]
    fn evicted_chunks_are_not_resurrected_but_snapshots_can_recover() {
        let mut caches = CloudWorkerCacheSet::default();
        let mut scratch = String::new();
        for index in 0..129 {
            append_streamed_message(
                &mut caches,
                &mut scratch,
                &"devin-one".into(),
                StreamMessageKind::AgentMessage,
                &format!("message-{index}"),
                "partial",
                MessageSource::Devin,
            );
        }
        append_streamed_message(
            &mut caches,
            &mut scratch,
            &"devin-one".into(),
            StreamMessageKind::AgentMessage,
            "message-0",
            "suffix",
            MessageSource::Devin,
        );
        replace_streamed_message(
            &mut caches,
            &mut scratch,
            &"devin-one".into(),
            StreamMessageKind::AgentMessage,
            "message-0",
            "complete",
            MessageSource::Devin,
        );
        let cache = caches.get("devin-one").unwrap();
        let messages: Vec<_> = cache.tail().messages().collect();
        assert!(
            !messages
                .iter()
                .any(|message| message.text == "partialsuffix")
        );
        assert_eq!(
            messages.last().map(|message| message.text.as_str()),
            Some("complete")
        );
    }

    #[test]
    fn live_chunks_are_visible_before_turn_completion() {
        let mut caches = CloudWorkerCacheSet::default();
        let mut scratch = String::new();
        for text in ["hello", " world"] {
            append_streamed_message(
                &mut caches,
                &mut scratch,
                &"devin-one".into(),
                StreamMessageKind::AgentMessage,
                "message",
                text,
                MessageSource::Devin,
            );
        }
        let cache = caches.get("devin-one").unwrap();
        assert_eq!(cache.tail().len(), 1);
        assert_eq!(cache.tail().latest().unwrap().text, "hello world");
    }

    #[test]
    fn snapshots_replace_live_messages_without_duplicating_them() {
        let mut caches = CloudWorkerCacheSet::default();
        let mut scratch = String::new();
        append_streamed_message(
            &mut caches,
            &mut scratch,
            &"devin-one".into(),
            StreamMessageKind::AgentMessage,
            "message",
            "draft",
            MessageSource::Devin,
        );
        replace_streamed_message(
            &mut caches,
            &mut scratch,
            &"devin-one".into(),
            StreamMessageKind::AgentMessage,
            "message",
            "final",
            MessageSource::Devin,
        );
        let cache = caches.get("devin-one").unwrap();
        let texts: Vec<_> = cache
            .tail()
            .messages()
            .map(|message| message.text.as_str())
            .collect();
        assert_eq!(texts, ["final"]);
    }

    #[test]
    fn message_kinds_have_independent_id_spaces() {
        let mut caches = CloudWorkerCacheSet::default();
        let mut scratch = String::new();
        append_streamed_message(
            &mut caches,
            &mut scratch,
            &"devin-one".into(),
            StreamMessageKind::UserMessage,
            "same",
            "user",
            MessageSource::User,
        );
        append_streamed_message(
            &mut caches,
            &mut scratch,
            &"devin-one".into(),
            StreamMessageKind::AgentMessage,
            "same",
            "agent",
            MessageSource::Devin,
        );
        let cache = caches.get("devin-one").unwrap();
        let texts: Vec<_> = cache
            .tail()
            .messages()
            .map(|message| message.text.as_str())
            .collect();
        assert_eq!(texts, ["user", "agent"]);
    }

    #[test]
    fn empty_snapshots_clear_retained_output_without_creating_rows() {
        let mut caches = CloudWorkerCacheSet::default();
        let mut scratch = String::new();
        append_streamed_message(
            &mut caches,
            &mut scratch,
            &"devin-one".into(),
            StreamMessageKind::AgentMessage,
            "message",
            "stale output",
            MessageSource::Devin,
        );
        replace_streamed_message(
            &mut caches,
            &mut scratch,
            &"devin-one".into(),
            StreamMessageKind::AgentMessage,
            "message",
            "",
            MessageSource::Devin,
        );
        assert!(
            !caches
                .get("devin-one")
                .unwrap()
                .tail()
                .messages()
                .any(|message| message.event_id.contains("message"))
        );
        replace_streamed_message(
            &mut caches,
            &mut scratch,
            &"devin-one".into(),
            StreamMessageKind::AgentMessage,
            "absent",
            "",
            MessageSource::Devin,
        );
        assert_eq!(caches.get("devin-one").unwrap().tail().len(), 0);
        append_streamed_message(
            &mut caches,
            &mut scratch,
            &"devin-one".into(),
            StreamMessageKind::AgentMessage,
            "absent",
            "new output",
            MessageSource::Devin,
        );
        assert_eq!(
            caches
                .get("devin-one")
                .unwrap()
                .tail()
                .latest()
                .map(|message| message.text.as_str()),
            Some("new output")
        );
    }

    #[test]
    fn chunks_can_reuse_ids_cleared_by_empty_snapshots() {
        let mut caches = CloudWorkerCacheSet::default();
        let mut scratch = String::new();
        let session_id: Arc<str> = "devin-one".into();
        append_streamed_message(
            &mut caches,
            &mut scratch,
            &session_id,
            StreamMessageKind::AgentMessage,
            "message",
            "draft",
            MessageSource::Devin,
        );
        replace_streamed_message(
            &mut caches,
            &mut scratch,
            &session_id,
            StreamMessageKind::AgentMessage,
            "message",
            "",
            MessageSource::Devin,
        );
        append_streamed_message(
            &mut caches,
            &mut scratch,
            &session_id,
            StreamMessageKind::AgentMessage,
            "message",
            "new output",
            MessageSource::Devin,
        );
        assert_eq!(
            caches
                .get("devin-one")
                .unwrap()
                .tail()
                .latest()
                .unwrap()
                .text,
            "new output"
        );
    }

    #[test]
    fn evicted_stream_chunks_remain_ignored_after_other_messages_arrive() {
        let mut caches = CloudWorkerCacheSet::default();
        let mut scratch = String::new();
        let session_id: Arc<str> = "devin-one".into();
        append_streamed_message(
            &mut caches,
            &mut scratch,
            &session_id,
            StreamMessageKind::AgentMessage,
            "target",
            "start",
            MessageSource::Devin,
        );
        for index in 0..140 {
            append_streamed_message(
                &mut caches,
                &mut scratch,
                &session_id,
                StreamMessageKind::AgentMessage,
                &format!("message-{index}"),
                "body",
                MessageSource::Devin,
            );
        }
        append_streamed_message(
            &mut caches,
            &mut scratch,
            &session_id,
            StreamMessageKind::AgentMessage,
            "target",
            "suffix",
            MessageSource::Devin,
        );
        let cache = caches.get("devin-one").unwrap();
        assert!(
            !cache
                .tail()
                .messages()
                .any(|message| message.text == "suffix")
        );
    }

    #[test]
    fn stream_caches_use_compact_seen_rings() {
        let mut caches = CloudWorkerCacheSet::default();
        let mut scratch = String::new();
        append_streamed_message(
            &mut caches,
            &mut scratch,
            &"devin-one".into(),
            StreamMessageKind::AgentMessage,
            "message",
            "hello",
            MessageSource::Devin,
        );
        assert_eq!(
            caches.get("devin-one").unwrap().tail().seen_id_limit(),
            STREAM_SEEN_IDS
        );
    }

    #[test]
    fn idle_stream_events_compact_live_cache_capacity() {
        let mut caches = CloudWorkerCacheSet::default();
        let mut scratch = String::new();
        let session_id: Arc<str> = "devin-one".into();
        append_streamed_message(
            &mut caches,
            &mut scratch,
            &session_id,
            StreamMessageKind::AgentMessage,
            "message",
            &"x".repeat(1000),
            MessageSource::Devin,
        );
        append_streamed_message(
            &mut caches,
            &mut scratch,
            &session_id,
            StreamMessageKind::AgentMessage,
            "message",
            "y",
            MessageSource::Devin,
        );
        let before = caches
            .get("devin-one")
            .unwrap()
            .tail()
            .latest()
            .unwrap()
            .text
            .capacity();
        assert!(before > 1001);
        ingest_streamed_event(
            &AcpSessionEvent {
                session_id: session_id.clone(),
                event: AcpStreamEvent::State(AcpStreamState::Idle {
                    stop_reason: "end_turn".into(),
                }),
            },
            &mut caches,
            &mut scratch,
        );
        let message = caches.get("devin-one").unwrap().tail().latest().unwrap();
        assert_eq!(message.text.len(), 1001);
        assert!(message.text.capacity() < before);
    }

    #[test]
    fn repeated_usage_updates_reuse_currency_allocation() {
        let session_id: Arc<str> = "devin-one".into();
        let mut usage = HashMap::new();
        for amount in [1.0, 2.0] {
            record_streamed_usage(
                &AcpSessionEvent {
                    session_id: session_id.clone(),
                    event: AcpStreamEvent::Usage(crate::cloud::acp::AcpStreamUsage {
                        used: Some(10),
                        size: Some(100),
                        cost: crate::cloud::acp::AcpStreamUsageCost::Amount {
                            amount,
                            currency: "USD".into(),
                        },
                    }),
                },
                &mut usage,
            );
        }
        let cost = usage[&*session_id].cost.as_ref().unwrap();
        assert_eq!(cost.amount, 2.0);
        let first_ptr = cost.currency.as_ptr();
        record_streamed_usage(
            &AcpSessionEvent {
                session_id: session_id.clone(),
                event: AcpStreamEvent::Usage(crate::cloud::acp::AcpStreamUsage {
                    used: Some(11),
                    size: Some(100),
                    cost: crate::cloud::acp::AcpStreamUsageCost::Amount {
                        amount: 3.0,
                        currency: "USD".into(),
                    },
                }),
            },
            &mut usage,
        );
        let cost = usage[&*session_id].cost.as_ref().unwrap();
        assert_eq!(cost.amount, 3.0);
        assert_eq!(cost.currency.as_ptr(), first_ptr);
        record_streamed_usage(
            &AcpSessionEvent {
                session_id: session_id.clone(),
                event: AcpStreamEvent::Usage(crate::cloud::acp::AcpStreamUsage {
                    used: None,
                    size: None,
                    cost: crate::cloud::acp::AcpStreamUsageCost::Unchanged,
                }),
            },
            &mut usage,
        );
        assert_eq!(usage[&*session_id].context_used, 11);
        assert_eq!(usage[&*session_id].context_size, 100);
    }

    #[test]
    fn cache_restore_guard_preserves_live_output_on_drop() {
        let mut caches = CloudWorkerCacheSet::default();
        caches.ensure("devin-one").tail_mut().push(
            "existing",
            MessageSource::Devin,
            "existing output",
            1,
        );
        let projection = Arc::new(Mutex::new(CloudStreamProjection {
            caches: std::mem::take(&mut caches),
            usage: HashMap::new(),
            key_scratch: String::new(),
        }));
        if let Ok(mut projection) = projection.lock() {
            let mut scratch = String::new();
            append_streamed_message(
                &mut projection.caches,
                &mut scratch,
                &"devin-one".into(),
                StreamMessageKind::AgentMessage,
                "message",
                "partial output",
                MessageSource::Devin,
            );
        }
        {
            let _guard = CacheRestoreGuard {
                target: &mut caches,
                usage_target: &mut HashMap::new(),
                projection: Arc::clone(&projection),
            };
        }
        let cache = caches.get("devin-one").unwrap();
        let texts: Vec<_> = cache
            .tail()
            .messages()
            .map(|message| message.text.as_str())
            .collect();
        assert_eq!(texts, ["existing output", "partial output"]);
    }
}

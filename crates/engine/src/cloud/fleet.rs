use super::acp::{
    AcpCancellationOutcome, AcpPromptOutcome, AcpSessionEvent, AcpStreamEvent, AcpStreamState,
};
use super::backend::{CloudFleetSyncOutcome, CloudWorkerSpawn, DevinCloudBackend};
use super::cli::CommandSpec;
use super::client::CloudError;
use super::directory::{CloudSessionDirectory, CloudSessionSummary};
use super::tail::{CloudWorkerCache, CloudWorkerCacheSet, WorkerStatusSnapshot};
use super::types::{DevinSession, MessageSource, SessionsQuery, SessionsSyncState};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsStr;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const STREAM_ASSEMBLY_MAX_MESSAGES: usize = 128;
const STREAM_ASSEMBLY_MAX_BYTES: usize = 128 * 1024;
const STREAM_MESSAGE_MAX_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum StreamMessageKind {
    AgentMessage,
    AgentThought,
    UserMessage,
}

impl StreamMessageKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::AgentMessage => "agent-message",
            Self::AgentThought => "agent-thought",
            Self::UserMessage => "user-message",
        }
    }
}

type StreamMessageKey = (String, StreamMessageKind, String);

#[derive(Clone, Debug)]
struct PendingStreamedMessage {
    source: MessageSource,
    text: String,
    snapshot: bool,
}

/// Bounded assembly buffer for streaming chunks.
///
/// ACP chunks are incremental, while the transcript cache stores complete
/// messages. Chunks are therefore coalesced by their service-provided message id
/// and written to the bounded tail only when a turn reaches idle. If the
/// assembly budget is exhausted, the oldest incomplete message is discarded
/// instead of committing a fragment that later updates cannot correct. A full
/// snapshot for a discarded message may still recreate it because snapshots
/// carry complete replacement content.
struct CloudStreamProjection {
    caches: CloudWorkerCacheSet,
    assembly: StreamedMessageAssembly,
}

#[derive(Debug, Default)]
struct StreamedMessageAssembly {
    entries: HashMap<StreamMessageKey, PendingStreamedMessage>,
    order: VecDeque<StreamMessageKey>,
    dropped: HashSet<StreamMessageKey>,
    dropped_order: VecDeque<StreamMessageKey>,
    bytes: usize,
}

impl StreamedMessageAssembly {
    fn ingest(&mut self, event: &AcpSessionEvent, caches: &mut CloudWorkerCacheSet) {
        match &event.event {
            AcpStreamEvent::AgentText { message_id, text } => self.append(
                &event.session_id,
                StreamMessageKind::AgentMessage,
                message_id,
                text,
                MessageSource::Devin,
            ),
            AcpStreamEvent::AgentThought { message_id, text } => self.append(
                &event.session_id,
                StreamMessageKind::AgentThought,
                message_id,
                text,
                MessageSource::Devin,
            ),
            AcpStreamEvent::UserText { message_id, text } => self.append(
                &event.session_id,
                StreamMessageKind::UserMessage,
                message_id,
                text,
                MessageSource::User,
            ),
            AcpStreamEvent::AgentMessageSnapshot { message_id, text } => self.replace(
                &event.session_id,
                StreamMessageKind::AgentMessage,
                message_id,
                text,
                MessageSource::Devin,
            ),
            AcpStreamEvent::AgentThoughtSnapshot { message_id, text } => self.replace(
                &event.session_id,
                StreamMessageKind::AgentThought,
                message_id,
                text,
                MessageSource::Devin,
            ),
            AcpStreamEvent::UserMessageSnapshot { message_id, text } => self.replace(
                &event.session_id,
                StreamMessageKind::UserMessage,
                message_id,
                text,
                MessageSource::User,
            ),
            AcpStreamEvent::State(AcpStreamState::Idle { .. }) => {
                self.flush_session(&event.session_id, caches);
            }
            AcpStreamEvent::State(_) => {}
        }
    }

    fn append(
        &mut self,
        session_id: &str,
        kind: StreamMessageKind,
        message_id: &str,
        text: &str,
        source: MessageSource,
    ) {
        let key = (
            clip_stream_text(session_id, 256).to_owned(),
            kind,
            clip_stream_text(message_id, 256).to_owned(),
        );
        if self.dropped.contains(&key) {
            return;
        }
        if !self.entries.contains_key(&key) {
            self.order.push_back(key.clone());
            self.entries.insert(
                key.clone(),
                PendingStreamedMessage {
                    source,
                    text: String::new(),
                    snapshot: false,
                },
            );
        }
        if let Some(pending) = self.entries.get_mut(&key) {
            let remaining = STREAM_MESSAGE_MAX_BYTES.saturating_sub(pending.text.len());
            let addition = clip_stream_text(text, remaining);
            self.bytes = self.bytes.saturating_add(addition.len());
            pending.text.push_str(addition);
            pending.snapshot = false;
        }
        self.enforce_budget();
    }

    fn replace(
        &mut self,
        session_id: &str,
        kind: StreamMessageKind,
        message_id: &str,
        text: &str,
        source: MessageSource,
    ) {
        let key = (
            clip_stream_text(session_id, 256).to_owned(),
            kind,
            clip_stream_text(message_id, 256).to_owned(),
        );
        self.forget_dropped(&key);
        if !self.entries.contains_key(&key) {
            self.order.push_back(key.clone());
        }
        let text = clip_stream_text(text, STREAM_MESSAGE_MAX_BYTES).to_owned();
        match self.entries.entry(key) {
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                self.bytes = self
                    .bytes
                    .saturating_sub(entry.get().text.len())
                    .saturating_add(text.len());
                entry.get_mut().source = source;
                entry.get_mut().text = text;
                entry.get_mut().snapshot = true;
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                self.bytes = self.bytes.saturating_add(text.len());
                entry.insert(PendingStreamedMessage {
                    source,
                    text,
                    snapshot: true,
                });
            }
        }
        self.enforce_budget();
    }

    fn forget_dropped(&mut self, key: &StreamMessageKey) {
        if self.dropped.remove(key) {
            self.dropped_order.retain(|dropped| dropped != key);
        }
    }

    fn enforce_budget(&mut self) {
        while self.entries.len() > STREAM_ASSEMBLY_MAX_MESSAGES
            || self.bytes > STREAM_ASSEMBLY_MAX_BYTES
        {
            let position = self
                .order
                .iter()
                .position(|key| {
                    self.entries
                        .get(key)
                        .map(|pending| !pending.snapshot)
                        .unwrap_or(false)
                })
                .unwrap_or(0);
            let Some(key) = self.order.remove(position) else {
                break;
            };
            if let Some(pending) = self.entries.remove(&key) {
                self.bytes = self.bytes.saturating_sub(pending.text.len());
                if self.dropped.insert(key.clone()) {
                    self.dropped_order.push_back(key);
                    if self.dropped_order.len() > STREAM_ASSEMBLY_MAX_MESSAGES
                        && let Some(old) = self.dropped_order.pop_front()
                    {
                        self.dropped.remove(&old);
                    }
                }
            }
        }
    }

    fn flush_session(&mut self, session_id: &str, caches: &mut CloudWorkerCacheSet) {
        let keys: Vec<_> = self
            .order
            .iter()
            .filter(|(id, ..)| id == clip_stream_text(session_id, 256))
            .cloned()
            .collect();
        for key in keys {
            if let Some(pending) = self.entries.remove(&key) {
                self.bytes = self.bytes.saturating_sub(pending.text.len());
                push_streamed_message(caches, &key.0, key.1, &key.2, pending);
            }
        }
        self.order
            .retain(|(id, ..)| id != clip_stream_text(session_id, 256));
        let session_id = clip_stream_text(session_id, 256);
        self.dropped.retain(|(id, ..)| id != session_id);
        self.dropped_order.retain(|(id, ..)| id != session_id);
    }

    fn flush_all(&mut self, caches: &mut CloudWorkerCacheSet) {
        let keys: Vec<_> = self.order.drain(..).collect();
        self.bytes = 0;
        for key in keys {
            if let Some(pending) = self.entries.remove(&key)
                && pending.snapshot
            {
                push_streamed_message(caches, &key.0, key.1, &key.2, pending);
            }
        }
        self.dropped.clear();
        self.dropped_order.clear();
    }
}

fn push_streamed_message(
    caches: &mut CloudWorkerCacheSet,
    session_id: &str,
    kind: StreamMessageKind,
    message_id: &str,
    pending: PendingStreamedMessage,
) {
    if pending.text.is_empty() {
        return;
    }
    let event_id = format!("acp:{session_id}:{}:{message_id}", kind.as_str());
    caches.ensure(session_id).tail_mut().push(
        &event_id,
        pending.source,
        &pending.text,
        unix_timestamp_now(),
    );
}

fn clip_stream_text(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = 0;
    for (index, character) in text.char_indices() {
        let next = index + character.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    &text[..end]
}

struct CacheRestoreGuard<'a> {
    target: &'a mut CloudWorkerCacheSet,
    projection: Arc<Mutex<CloudStreamProjection>>,
}

impl Drop for CacheRestoreGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut projection) = self.projection.lock() {
            let projection = &mut *projection;
            let assembly = &mut projection.assembly;
            let caches = &mut projection.caches;
            assembly.flush_all(caches);
            *self.target = std::mem::take(caches);
        }
    }
}

fn unix_timestamp_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs().min(i64::MAX as u64) as i64)
        .unwrap_or(0)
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

    pub fn remove_worker(&mut self, session_id: &str) {
        self.directory.remove(session_id);
        self.caches.remove(session_id);
        self.stream_caches.remove(session_id);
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
            assembly: StreamedMessageAssembly::default(),
        }));
        let callback_projection = Arc::clone(&projection);
        let restore_caches = CacheRestoreGuard {
            target: &mut self.stream_caches,
            projection: Arc::clone(&projection),
        };
        let result = backend
            .stream_prompt_batch(prompts, move |event| {
                if let Ok(mut projection) = callback_projection.lock() {
                    let projection = &mut *projection;
                    let assembly = &mut projection.assembly;
                    let caches = &mut projection.caches;
                    assembly.ingest(&event, caches);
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
        mut on_event: F,
    ) -> Result<Vec<AcpPromptOutcome>, CloudError>
    where
        F: FnMut(AcpSessionEvent) + Send + 'static,
    {
        let backend = &self.backend;
        let projection = Arc::new(Mutex::new(CloudStreamProjection {
            caches: std::mem::take(&mut self.stream_caches),
            assembly: StreamedMessageAssembly::default(),
        }));
        let callback_projection = Arc::clone(&projection);
        let restore_caches = CacheRestoreGuard {
            target: &mut self.stream_caches,
            projection: Arc::clone(&projection),
        };
        let result = backend
            .stream_steered_prompts(prompts, move |event| {
                if let Ok(mut projection) = callback_projection.lock() {
                    let projection = &mut *projection;
                    let assembly = &mut projection.assembly;
                    let caches = &mut projection.caches;
                    assembly.ingest(&event, caches);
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
            assembly: StreamedMessageAssembly::default(),
        }));
        let callback_projection = Arc::clone(&projection);
        let restore_caches = CacheRestoreGuard {
            target: &mut self.stream_caches,
            projection: Arc::clone(&projection),
        };
        let result = backend
            .stream_resumed_sessions(session_ids, move |event| {
                if let Ok(mut projection) = callback_projection.lock() {
                    let projection = &mut *projection;
                    let assembly = &mut projection.assembly;
                    let caches = &mut projection.caches;
                    assembly.ingest(&event, caches);
                }
                on_event(event);
            })
            .await;
        drop(restore_caches);
        result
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
        }
        Ok(outcome)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicted_chunks_are_not_committed_but_snapshots_can_recover() {
        let mut assembly = StreamedMessageAssembly::default();
        let mut caches = CloudWorkerCacheSet::default();
        for index in 0..(STREAM_ASSEMBLY_MAX_MESSAGES + 1) {
            assembly.append(
                "devin-one",
                StreamMessageKind::AgentMessage,
                &format!("message-{index}"),
                "partial",
                MessageSource::Devin,
            );
        }
        assert!(caches.get("devin-one").is_none());
        assembly.append(
            "devin-one",
            StreamMessageKind::AgentMessage,
            "message-0",
            "suffix",
            MessageSource::Devin,
        );
        assembly.replace(
            "devin-one",
            StreamMessageKind::AgentMessage,
            "message-0",
            "complete",
            MessageSource::Devin,
        );
        assembly.flush_session("devin-one", &mut caches);
        let cache = caches.get("devin-one").unwrap();
        let messages: Vec<_> = cache.tail().messages().collect();
        assert_eq!(messages.len(), STREAM_ASSEMBLY_MAX_MESSAGES);
        let recovered: Vec<_> = messages
            .iter()
            .filter(|message| message.event_id == "acp:devin-one:agent-message:message-0")
            .collect();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].text, "complete");
        assert!(
            !messages
                .iter()
                .any(|message| message.text == "partialsuffix")
        );
    }

    #[test]
    fn budget_eviction_preserves_complete_snapshots_before_partial_chunks() {
        let mut assembly = StreamedMessageAssembly::default();
        let mut caches = CloudWorkerCacheSet::default();
        assembly.replace(
            "devin-one",
            StreamMessageKind::AgentMessage,
            "snapshot",
            "complete",
            MessageSource::Devin,
        );
        for index in 0..STREAM_ASSEMBLY_MAX_MESSAGES {
            assembly.append(
                "devin-two",
                StreamMessageKind::AgentMessage,
                &format!("partial-{index}"),
                "partial",
                MessageSource::Devin,
            );
        }
        assembly.flush_session("devin-one", &mut caches);
        let cache = caches.get("devin-one").unwrap();
        assert!(
            cache
                .tail()
                .messages()
                .any(|message| message.text == "complete")
        );
    }

    #[test]
    fn message_kinds_have_independent_id_spaces() {
        let mut assembly = StreamedMessageAssembly::default();
        let mut caches = CloudWorkerCacheSet::default();
        assembly.append(
            "devin-one",
            StreamMessageKind::UserMessage,
            "same",
            "user",
            MessageSource::User,
        );
        assembly.append(
            "devin-one",
            StreamMessageKind::AgentMessage,
            "same",
            "agent",
            MessageSource::Devin,
        );
        assembly.flush_session("devin-one", &mut caches);
        let cache = caches.get("devin-one").unwrap();
        let texts: Vec<_> = cache
            .tail()
            .messages()
            .map(|message| message.text.as_str())
            .collect();
        assert_eq!(texts, ["user", "agent"]);
    }

    #[test]
    fn cache_restore_guard_recovers_cache_and_snapshot_on_drop() {
        let mut caches = CloudWorkerCacheSet::default();
        caches.ensure("devin-one").tail_mut().push(
            "existing",
            MessageSource::Devin,
            "existing output",
            1,
        );
        let projection = Arc::new(Mutex::new(CloudStreamProjection {
            caches: std::mem::take(&mut caches),
            assembly: StreamedMessageAssembly::default(),
        }));
        if let Ok(mut projection) = projection.lock() {
            projection.assembly.replace(
                "devin-one",
                StreamMessageKind::AgentMessage,
                "snapshot",
                "snapshot output",
                MessageSource::Devin,
            );
        }
        {
            let _guard = CacheRestoreGuard {
                target: &mut caches,
                projection: Arc::clone(&projection),
            };
        }
        let cache = caches.get("devin-one").unwrap();
        let texts: Vec<_> = cache
            .tail()
            .messages()
            .map(|message| message.text.as_str())
            .collect();
        assert_eq!(texts, ["existing output", "snapshot output"]);
    }
}

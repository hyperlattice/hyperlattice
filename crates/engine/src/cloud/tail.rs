use super::types::{
    CloudWorkerState, DevinSession, DevinSessionStatus, DevinSessionStatusDetail, MessageSource,
    cloud_worker_state,
};
use serde::Deserialize;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::Arc;

const DEFAULT_MAX_MESSAGES: usize = 128;
const DEFAULT_MAX_BYTES: usize = 128 * 1024;
const DEFAULT_MAX_MESSAGE_BYTES: usize = 16 * 1024;
const DEFAULT_SEEN_IDS: usize = 256;
const MAX_MESSAGE_OBJECT_BYTES: usize = 64 * 1024;
const MAX_METADATA_STRING_BYTES: usize = 4 * 1024;
const MAX_LITERAL_BYTES: usize = 64;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TailMessage {
    pub event_id: String,
    pub source: MessageSource,
    pub text: String,
    pub created_at: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TailStats {
    pub kept_messages: usize,
    pub kept_bytes: usize,
    pub seen_messages: usize,
    pub duplicate_messages: usize,
}

/// Bounded, append-only view of a cloud worker's recent output.
///
/// Orchestrator reads are tail-oriented, so retaining the complete transcript
/// would make memory proportional to session age for no benefit. This type keeps
/// a bounded tail plus a small ring of recent event ids used to deduplicate the
/// overlap between incremental message pages. The ring is sized for one API
/// overlap page plus the retained tail rather than transcript length.
#[derive(Clone, Debug)]
pub struct MessageTail {
    max_messages: usize,
    max_bytes: usize,
    max_message_bytes: usize,
    max_seen_ids: usize,
    eviction_ring: bool,
    messages: VecDeque<TailMessage>,
    retired: Vec<TailMessage>,
    retired_capacity: usize,
    seen_hashes: HashSet<u64>,
    seen_order: VecDeque<u64>,
    live_positions: HashMap<u64, usize>,
    next_position: usize,
    base_position: usize,
    bytes: usize,
    seen_messages: usize,
    duplicate_messages: usize,
}

impl Default for MessageTail {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_MESSAGES, DEFAULT_MAX_BYTES)
    }
}

impl MessageTail {
    pub fn new(max_messages: usize, max_bytes: usize) -> Self {
        Self::with_message_limit(
            max_messages.max(1),
            max_bytes.max(1),
            DEFAULT_MAX_MESSAGE_BYTES,
        )
    }

    pub fn with_message_limit(
        max_messages: usize,
        max_bytes: usize,
        max_message_bytes: usize,
    ) -> Self {
        Self {
            max_messages: max_messages.max(1),
            max_bytes: max_bytes.max(1),
            max_message_bytes: max_message_bytes.max(1),
            max_seen_ids: DEFAULT_SEEN_IDS,
            eviction_ring: false,
            messages: VecDeque::new(),
            retired: Vec::new(),
            retired_capacity: 0,
            seen_hashes: HashSet::new(),
            seen_order: VecDeque::new(),
            live_positions: HashMap::new(),
            next_position: 0,
            base_position: 0,
            bytes: 0,
            seen_messages: 0,
            duplicate_messages: 0,
        }
    }

    /// Uses the seen ring as a bounded record of recently evicted live IDs
    /// rather than a first-seen transcript-overlap filter.
    pub(crate) fn with_eviction_ring(mut self, max_seen_ids: usize) -> Self {
        self.max_seen_ids = max_seen_ids.max(1);
        self.eviction_ring = true;
        self
    }

    #[cfg(test)]
    pub(crate) fn seen_id_limit(&self) -> usize {
        self.max_seen_ids
    }

    pub fn push(
        &mut self,
        event_id: &str,
        source: MessageSource,
        text: &str,
        created_at: i64,
    ) -> bool {
        if event_id.is_empty() {
            return false;
        }
        self.seen_messages = self.seen_messages.saturating_add(1);
        let hash = event_hash(event_id);
        if self.seen_hashes.contains(&hash) {
            self.duplicate_messages = self.duplicate_messages.saturating_add(1);
            return false;
        }

        let text = clip_text(text, self.max_message_bytes);
        self.bytes = self
            .bytes
            .saturating_add(event_id.len())
            .saturating_add(text.len());
        self.remember_first_seen(hash);
        let mut slot = self.take_retired_slot();
        slot.event_id.clear();
        Self::prepare_retained_text(&mut slot.event_id, event_id.len());
        slot.event_id.push_str(event_id);
        slot.source = source;
        slot.text.clear();
        Self::prepare_retained_text(&mut slot.text, text.len());
        slot.text.push_str(text);
        slot.created_at = created_at;
        self.live_positions.insert(hash, self.next_position);
        self.next_position = self.next_position.saturating_add(1);
        self.messages.push_back(slot);
        self.evict();
        true
    }

    /// Appends a live-stream chunk to a mutable message keyed by `event_id`.
    ///
    /// Unlike `push`, this is not idempotent transcript insertion: streaming
    /// chunks for one service-provided message id must extend the same retained
    /// message. If the message has already been evicted, later chunks are
    /// ignored rather than resurrecting a misleading suffix. A full snapshot can
    /// still recreate it through `replace_live`.
    pub fn append_live(
        &mut self,
        event_id: &str,
        source: MessageSource,
        text: &str,
        created_at: i64,
    ) -> bool {
        if event_id.is_empty() {
            return false;
        }
        let hash = event_hash(event_id);
        if let Some(position) = self.live_position(event_id, hash) {
            let mut changed = false;
            if let Some(message) = self.messages.get_mut(position) {
                let remaining = self.max_message_bytes.saturating_sub(message.text.len());
                let addition = clip_text(text, remaining);
                if !addition.is_empty() {
                    self.bytes = self.bytes.saturating_add(addition.len());
                    message.text.push_str(addition);
                    changed = true;
                }
                message.source = source;
                message.created_at = created_at;
            }
            if changed {
                self.evict();
            }
            return changed;
        }

        if self.seen_hashes.contains(&hash) {
            self.duplicate_messages = self.duplicate_messages.saturating_add(1);
            return false;
        }
        self.seen_messages = self.seen_messages.saturating_add(1);
        self.remember_first_seen(hash);

        let text = clip_text(text, self.max_message_bytes);
        self.bytes = self
            .bytes
            .saturating_add(event_id.len())
            .saturating_add(text.len());
        let mut slot = self.take_retired_slot();
        slot.event_id.clear();
        Self::prepare_retained_text(&mut slot.event_id, event_id.len());
        slot.event_id.push_str(event_id);
        slot.source = source;
        slot.text.clear();
        Self::prepare_retained_text(&mut slot.text, text.len());
        slot.text.push_str(text);
        slot.created_at = created_at;
        self.live_positions.insert(hash, self.next_position);
        self.next_position = self.next_position.saturating_add(1);
        self.messages.push_back(slot);
        self.evict();
        true
    }

    /// Replaces a live-stream message with a complete protocol snapshot.
    /// Snapshots are recovery points: they may recreate a message whose earlier
    /// chunks were evicted, and they reuse the existing allocation in place when
    /// the message is still retained.
    pub fn replace_live(
        &mut self,
        event_id: &str,
        source: MessageSource,
        text: &str,
        created_at: i64,
    ) -> bool {
        if event_id.is_empty() {
            return false;
        }
        let hash = event_hash(event_id);
        let text = clip_text(text, self.max_message_bytes);
        if text.is_empty() {
            let Some(position) = self.live_position(event_id, hash) else {
                return false;
            };
            if let Some(mut message) = self.messages.remove(position) {
                self.bytes = self
                    .bytes
                    .saturating_sub(message.event_id.len() + message.text.len());
                message.event_id.clear();
                message.text.clear();
                self.retire_slot(message);
            }
            self.live_positions.remove(&hash);
            if self.eviction_ring {
                self.remember_evicted(hash);
            } else {
                self.forget_seen(hash);
            }
            self.rebuild_live_positions();
            return true;
        }
        let was_seen = self.seen_hashes.contains(&hash);
        if self.eviction_ring {
            self.forget_seen(hash);
        }
        if !was_seen {
            self.seen_messages = self.seen_messages.saturating_add(1);
            self.remember_first_seen(hash);
        }
        if let Some(position) = self.live_position(event_id, hash) {
            if let Some(message) = self.messages.get_mut(position) {
                self.bytes = self
                    .bytes
                    .saturating_sub(message.text.len())
                    .saturating_add(text.len());
                message.source = source;
                message.text.clear();
                Self::prepare_retained_text(&mut message.text, text.len());
                message.text.push_str(text);
                message.created_at = created_at;
            }
        } else {
            self.bytes = self
                .bytes
                .saturating_add(event_id.len())
                .saturating_add(text.len());
            let mut slot = self.take_retired_slot();
            slot.event_id.clear();
            Self::prepare_retained_text(&mut slot.event_id, event_id.len());
            slot.event_id.push_str(event_id);
            slot.source = source;
            slot.text.clear();
            Self::prepare_retained_text(&mut slot.text, text.len());
            slot.text.push_str(text);
            slot.created_at = created_at;
            self.live_positions.insert(hash, self.next_position);
            self.next_position = self.next_position.saturating_add(1);
            self.messages.push_back(slot);
        }
        self.evict();
        true
    }

    /// Releases hidden reuse capacity once a worker reaches a terminal or idle synced
    /// state. Retained output remains intact, but terminal workers no longer
    /// carry the slack needed for efficient append reuse.
    pub(crate) fn compact_inactive(&mut self) {
        for message in &mut self.messages {
            if message.event_id.capacity() > message.event_id.len() {
                message.event_id.shrink_to(message.event_id.len());
            }
            if message.text.capacity() > message.text.len() {
                message.text.shrink_to(message.text.len());
            }
        }
        self.retired = Vec::new();
        self.retired_capacity = 0;
        self.messages.shrink_to_fit();
        self.seen_hashes.shrink_to_fit();
        self.seen_order.shrink_to_fit();
        self.live_positions.shrink_to_fit();
    }

    fn take_retired_slot(&mut self) -> TailMessage {
        let Some(slot) = self.retired.pop() else {
            return TailMessage::default();
        };
        self.retired_capacity = self
            .retired_capacity
            .saturating_sub(message_capacity(&slot));
        slot
    }

    fn retire_slot(&mut self, message: TailMessage) {
        let capacity = message_capacity(&message);
        if self.retired.len() < self.max_messages
            && self.retired_capacity.saturating_add(capacity) <= self.max_bytes
        {
            self.retired_capacity = self.retired_capacity.saturating_add(capacity);
            self.retired.push(message);
        }
    }

    fn prepare_retained_text(value: &mut String, needed: usize) {
        if value.capacity() > needed.saturating_mul(2).max(256) {
            value.shrink_to(needed);
        }
    }

    fn remember_first_seen(&mut self, hash: u64) {
        if self.eviction_ring {
            return;
        }
        self.seen_hashes.insert(hash);
        self.seen_order.push_back(hash);
        while self.seen_order.len() > self.max_seen_ids {
            if let Some(old) = self.seen_order.pop_front() {
                self.seen_hashes.remove(&old);
            }
        }
    }

    fn remember_evicted(&mut self, hash: u64) {
        self.seen_order.retain(|seen| *seen != hash);
        self.seen_hashes.insert(hash);
        self.seen_order.push_back(hash);
        while self.seen_order.len() > self.max_seen_ids {
            if let Some(old) = self.seen_order.pop_front() {
                self.seen_hashes.remove(&old);
            }
        }
    }

    fn forget_seen(&mut self, hash: u64) {
        if self.seen_hashes.remove(&hash) {
            self.seen_order.retain(|seen| *seen != hash);
        }
    }

    fn rebuild_live_positions(&mut self) {
        self.live_positions.clear();
        for (position, message) in self.messages.iter().enumerate() {
            self.live_positions
                .insert(event_hash(&message.event_id), position);
        }
        self.base_position = 0;
        self.next_position = self.messages.len();
    }

    fn live_position(&self, event_id: &str, hash: u64) -> Option<usize> {
        let absolute = self.live_positions.get(&hash).copied()?;
        let position = absolute.checked_sub(self.base_position)?;
        let message = self.messages.get(position)?;
        (message.event_id == event_id).then_some(position)
    }

    fn evict(&mut self) {
        while self.messages.len() > self.max_messages || self.bytes > self.max_bytes {
            let Some(message) = self.messages.pop_front() else {
                break;
            };
            self.bytes = self
                .bytes
                .saturating_sub(message.event_id.len() + message.text.len());
            let hash = event_hash(&message.event_id);
            self.live_positions.remove(&hash);
            if self.eviction_ring {
                self.remember_evicted(hash);
            }
            self.base_position = self.base_position.saturating_add(1);
            self.retire_slot(message);
        }
    }

    pub fn messages(&self) -> impl DoubleEndedIterator<Item = &TailMessage> {
        self.messages.iter()
    }

    pub fn latest(&self) -> Option<&TailMessage> {
        self.messages.back()
    }

    pub fn stats(&self) -> TailStats {
        TailStats {
            kept_messages: self.messages.len(),
            kept_bytes: self.bytes,
            seen_messages: self.seen_messages,
            duplicate_messages: self.duplicate_messages,
        }
    }

    pub fn len(&self) -> usize {
        self.messages.len()
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }
}

fn message_capacity(message: &TailMessage) -> usize {
    message
        .event_id
        .capacity()
        .saturating_add(message.text.capacity())
}

fn event_hash(event_id: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in event_id.as_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn clip_text(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkerStatusSnapshot {
    pub updated_at: i64,
    pub status: DevinSessionStatus,
    pub status_detail: Option<DevinSessionStatusDetail>,
}

impl From<&DevinSession> for WorkerStatusSnapshot {
    fn from(session: &DevinSession) -> Self {
        Self {
            updated_at: session.updated_at,
            status: session.status,
            status_detail: session.status_detail,
        }
    }
}

/// Per-worker polling cache. The expensive transcript endpoint is read only
/// when the session status fingerprint changes; message pages then resume near
/// the final page and deduplicate their overlap instead of rescanning the full
/// transcript on every poll.
#[derive(Clone, Debug, Default)]
pub struct CloudWorkerCache {
    tail: MessageTail,
    status: Option<WorkerStatusSnapshot>,
    messages_synced: Option<WorkerStatusSnapshot>,
    message_cursor: Option<String>,
}

impl CloudWorkerCache {
    pub fn new(tail: MessageTail) -> Self {
        Self {
            tail,
            ..Self::default()
        }
    }

    pub fn tail(&self) -> &MessageTail {
        &self.tail
    }

    pub fn tail_mut(&mut self) -> &mut MessageTail {
        &mut self.tail
    }

    pub fn status(&self) -> Option<WorkerStatusSnapshot> {
        self.status
    }

    /// Records the latest lightweight session status and returns whether the
    /// transcript needs to be synchronized.
    pub fn begin_session_sync(&mut self, snapshot: WorkerStatusSnapshot) -> bool {
        let needs_messages =
            self.status != Some(snapshot) || self.messages_synced != Some(snapshot);
        self.status = Some(snapshot);
        needs_messages
    }

    pub fn finish_message_sync(&mut self) {
        if let Some(status) = self.status {
            self.messages_synced = Some(status);
            let inactive = matches!(
                cloud_worker_state(status.status, status.status_detail),
                CloudWorkerState::WaitingForApproval
                    | CloudWorkerState::WaitingForInput
                    | CloudWorkerState::Done
                    | CloudWorkerState::Failed
                    | CloudWorkerState::Cancelled
                    | CloudWorkerState::Suspended
            );
            if inactive {
                self.tail.compact_inactive();
            }
        }
    }

    pub fn pending_snapshot(&self) -> Option<WorkerStatusSnapshot> {
        self.status
            .filter(|snapshot| self.messages_synced != Some(*snapshot))
    }

    pub fn message_cursor(&self) -> Option<&str> {
        self.message_cursor.as_deref()
    }

    pub fn set_message_cursor(&mut self, cursor: Option<String>) {
        self.message_cursor = cursor;
    }
}

/// A fleet of per-worker transcript caches keyed by unique session id.
///
/// The vec-backed representation lets bounded-concurrency synchronization borrow
/// disjoint worker caches mutably without unsafe code or locking, while the
/// session-index map keeps individual worker lookups constant time.
#[derive(Clone, Debug, Default)]
pub struct CloudWorkerCacheSet {
    workers: Vec<(Arc<str>, CloudWorkerCache)>,
    indices: HashMap<Arc<str>, usize>,
}

impl CloudWorkerCacheSet {
    pub fn len(&self) -> usize {
        self.workers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.workers.is_empty()
    }

    pub fn get(&self, session_id: &str) -> Option<&CloudWorkerCache> {
        self.position(session_id)
            .and_then(|index| self.workers.get(index))
            .map(|(_, cache)| cache)
    }

    pub fn get_mut(&mut self, session_id: &str) -> Option<&mut CloudWorkerCache> {
        let index = self.position(session_id)?;
        self.workers.get_mut(index).map(|(_, cache)| cache)
    }

    pub fn ensure(&mut self, session_id: &str) -> &mut CloudWorkerCache {
        if let Some(index) = self.position(session_id) {
            return &mut self.workers[index].1;
        }
        self.ensure_shared(&session_id.into())
    }

    pub(crate) fn ensure_shared(&mut self, key: &Arc<str>) -> &mut CloudWorkerCache {
        self.ensure_shared_with(key, CloudWorkerCache::default)
    }

    pub(crate) fn ensure_shared_with<F>(
        &mut self,
        key: &Arc<str>,
        make_cache: F,
    ) -> &mut CloudWorkerCache
    where
        F: FnOnce() -> CloudWorkerCache,
    {
        if let Some(index) = self.position(key) {
            return &mut self.workers[index].1;
        }
        let index = self.workers.len();
        self.workers.push((key.clone(), make_cache()));
        self.indices.insert(key.clone(), index);
        &mut self.workers[index].1
    }

    pub fn remove(&mut self, session_id: &str) -> Option<CloudWorkerCache> {
        let index = self.indices.remove(session_id)?;
        let (_, cache) = self.workers.swap_remove(index);
        if index < self.workers.len() {
            let swapped_id = self.workers[index].0.clone();
            self.indices.insert(swapped_id, index);
        }
        Some(cache)
    }

    pub fn workers(&self) -> &[(Arc<str>, CloudWorkerCache)] {
        &self.workers
    }

    fn position(&self, session_id: &str) -> Option<usize> {
        self.indices.get(session_id).copied()
    }

    pub(crate) fn targets_for_changed(
        &mut self,
        changed: Vec<(Arc<str>, WorkerStatusSnapshot)>,
    ) -> Vec<(Arc<str>, WorkerStatusSnapshot, &mut CloudWorkerCache)> {
        let mut changed_map = HashMap::with_capacity(changed.len());
        let mut missing = Vec::new();
        for (session_id, snapshot) in changed {
            if self.position(&session_id).is_none() && !changed_map.contains_key(&session_id) {
                missing.push(session_id.clone());
            }
            changed_map.insert(session_id, snapshot);
        }
        for session_id in missing {
            let index = self.workers.len();
            self.workers
                .push((session_id.clone(), CloudWorkerCache::default()));
            self.indices.insert(session_id, index);
        }
        let mut changed = changed_map;
        self.workers
            .iter_mut()
            .filter_map(|(session_id, cache)| {
                changed
                    .remove(session_id.as_ref())
                    .or_else(|| cache.pending_snapshot())
                    .map(|snapshot| (session_id.clone(), snapshot, cache))
            })
            .collect()
    }
}

fn parse_wire_message(bytes: &[u8], tail: &mut MessageTail) -> Result<(), String> {
    let wire: WireMessage<'_> =
        sonic_rs::from_slice(bytes).map_err(|error| format!("invalid message object: {error}"))?;
    let source = match wire.source.as_ref() {
        "devin" => MessageSource::Devin,
        "user" => MessageSource::User,
        _ => MessageSource::Unknown,
    };
    tail.push(
        wire.event_id.as_ref(),
        source,
        wire.message.as_ref(),
        wire.created_at,
    );
    Ok(())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MessagePageMetadata {
    pub end_cursor: Option<String>,
    pub has_next_page: bool,
    pub total: Option<u64>,
    pub items_seen: usize,
    pub oversized_items: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageParseError {
    pub offset: usize,
    pub message: String,
}

impl fmt::Display for MessageParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid message page at byte {}: {}",
            self.offset, self.message
        )
    }
}

impl std::error::Error for MessageParseError {}

#[derive(Deserialize)]
struct WireMessage<'a> {
    #[serde(borrow)]
    event_id: Cow<'a, str>,
    #[serde(borrow)]
    source: Cow<'a, str>,
    #[serde(borrow)]
    message: Cow<'a, str>,
    created_at: i64,
}

/// Incremental parser for `GET .../messages` responses.
///
/// It extracts complete objects from the top-level `items` array as they arrive
/// and copies only the bounded tail. The full response is never materialized,
/// which keeps peak memory independent of transcript size. It also captures the
/// small amount of top-level pagination metadata needed by the API client.
pub struct MessagePageParser {
    in_string: bool,
    escaped: bool,
    obj_depth: usize,
    arr_depth: usize,
    in_items: bool,
    saw_items: bool,
    items_arr_depth: usize,
    item: Option<Vec<u8>>,
    item_overflow: bool,
    // While true, the active object exists only in the caller's current input
    // slice. If the object crosses a slice boundary, the partial prefix is
    // copied once and later bytes use the normal incremental copy path.
    item_deferred: bool,
    item_start: usize,
    max_item_bytes: usize,
    spare_item: Option<Vec<u8>>,
    active_string: Option<Vec<u8>>,
    pending_string: Option<Vec<u8>>,
    current_key: Option<String>,
    literal: Option<Vec<u8>>,
    end_cursor: Option<String>,
    has_next_page: bool,
    total: Option<u64>,
    items_seen: usize,
    oversized_items: usize,
    offset: usize,
}

impl Default for MessagePageParser {
    fn default() -> Self {
        Self::new()
    }
}

impl MessagePageParser {
    pub fn new() -> Self {
        Self {
            in_string: false,
            escaped: false,
            obj_depth: 0,
            arr_depth: 0,
            in_items: false,
            saw_items: false,
            items_arr_depth: 0,
            item: None,
            item_overflow: false,
            item_deferred: false,
            item_start: 0,
            max_item_bytes: MAX_MESSAGE_OBJECT_BYTES,
            spare_item: None,
            active_string: None,
            pending_string: None,
            current_key: None,
            literal: None,
            end_cursor: None,
            has_next_page: false,
            total: None,
            items_seen: 0,
            oversized_items: 0,
            offset: 0,
        }
    }

    pub(crate) fn with_item_limit(max_item_bytes: usize) -> Self {
        Self {
            max_item_bytes: max_item_bytes.max(1),
            ..Self::new()
        }
    }

    pub fn feed(&mut self, bytes: &[u8], tail: &mut MessageTail) -> Result<(), MessageParseError> {
        self.feed_items(bytes, &mut |item| parse_wire_message(item, tail))
    }

    pub(crate) fn feed_items<F>(
        &mut self,
        bytes: &[u8],
        parse_item: &mut F,
    ) -> Result<(), MessageParseError>
    where
        F: FnMut(&[u8]) -> Result<(), String>,
    {
        let chunk_base = self.offset;
        let mut position = 0;
        while position < bytes.len() {
            if self.in_string && !self.escaped {
                let haystack = &bytes[position..];
                let Some(special) = memchr::memchr2(b'\\', b'"', haystack) else {
                    self.append_string_slice(haystack)?;
                    self.offset = self.offset.saturating_add(haystack.len());
                    break;
                };
                if special > 0 {
                    self.append_string_slice(&haystack[..special])?;
                    self.offset = self.offset.saturating_add(special);
                }
                position += special;
            }
            let byte = bytes[position];
            if self.feed_byte(byte)? {
                self.finish_item(bytes, chunk_base, position, parse_item)?;
            }
            self.offset = self.offset.saturating_add(1);
            position += 1;
        }
        self.flush_deferred_item(bytes, chunk_base);
        Ok(())
    }

    fn append_string_slice(&mut self, bytes: &[u8]) -> Result<(), MessageParseError> {
        self.append_item_slice(bytes);
        if let Some(active) = &mut self.active_string {
            if active.len().saturating_add(bytes.len()) > MAX_METADATA_STRING_BYTES {
                return Err(self.error("oversized top-level string"));
            }
            active.extend_from_slice(bytes);
        }
        Ok(())
    }

    fn push_item_byte(&mut self, byte: u8) {
        if self.item_deferred {
            return;
        }
        if let Some(item) = &mut self.item {
            if item.len() < self.max_item_bytes {
                item.push(byte);
            } else {
                self.item_overflow = true;
            }
        }
    }

    fn append_item_slice(&mut self, bytes: &[u8]) {
        if self.item_deferred {
            return;
        }
        self.append_item_slice_inner(bytes);
    }

    fn append_item_slice_inner(&mut self, bytes: &[u8]) {
        if let Some(item) = &mut self.item {
            let remaining = self.max_item_bytes.saturating_sub(item.len());
            let kept = remaining.min(bytes.len());
            item.extend_from_slice(&bytes[..kept]);
            if kept < bytes.len() {
                self.item_overflow = true;
            }
        }
    }

    fn flush_deferred_item(&mut self, bytes: &[u8], chunk_base: usize) {
        if !self.item_deferred {
            return;
        }
        let start = self.item_start.saturating_sub(chunk_base);
        debug_assert!(start <= bytes.len());
        self.item_deferred = false;
        self.append_item_slice_inner(&bytes[start.min(bytes.len())..]);
    }

    fn finish_item<F>(
        &mut self,
        bytes: &[u8],
        chunk_base: usize,
        end_position: usize,
        parse_item: &mut F,
    ) -> Result<(), MessageParseError>
    where
        F: FnMut(&[u8]) -> Result<(), String>,
    {
        let mut item = self.item.take().expect("item is present while feeding it");
        let direct_start = self.item_start.saturating_sub(chunk_base);
        let direct = self.item_deferred && self.item_start >= chunk_base;
        let direct_len = end_position.saturating_add(1).saturating_sub(direct_start);
        if self.item_overflow || (direct && direct_len > self.max_item_bytes) {
            self.oversized_items = self.oversized_items.saturating_add(1);
        } else if direct {
            parse_item(&bytes[direct_start..=end_position])
                .map_err(|message| self.error(message))?;
        } else {
            debug_assert!(!self.item_deferred);
            parse_item(&item).map_err(|message| self.error(message))?;
        }
        self.items_seen = self.items_seen.saturating_add(1);
        self.item_overflow = false;
        self.item_deferred = false;
        self.item_start = 0;
        item.clear();
        self.spare_item = Some(item);
        Ok(())
    }

    pub fn finish(self) -> Result<MessagePageMetadata, MessageParseError> {
        if self.in_string {
            return Err(self.error("unterminated string"));
        }
        if self.item.is_some() {
            return Err(self.error("unterminated message object"));
        }
        if self.literal.is_some() {
            return Err(self.error("unterminated scalar value"));
        }
        if self.obj_depth != 0 || self.arr_depth != 0 {
            return Err(self.error("unterminated JSON document"));
        }
        if !self.saw_items {
            return Err(self.error("page omitted its items array"));
        }
        Ok(MessagePageMetadata {
            end_cursor: self.end_cursor,
            has_next_page: self.has_next_page,
            total: self.total,
            items_seen: self.items_seen,
            oversized_items: self.oversized_items,
        })
    }

    fn error(&self, message: impl Into<String>) -> MessageParseError {
        MessageParseError {
            offset: self.offset,
            message: message.into(),
        }
    }

    fn feed_byte(&mut self, byte: u8) -> Result<bool, MessageParseError> {
        if self.in_string {
            self.push_item_byte(byte);
            if let Some(active) = &mut self.active_string {
                if active.len() >= MAX_METADATA_STRING_BYTES {
                    return Err(self.error("oversized top-level string"));
                }
                active.push(byte);
            }
            if self.escaped {
                self.escaped = false;
            } else {
                match byte {
                    b'\\' => self.escaped = true,
                    b'"' => {
                        self.in_string = false;
                        if let Some(active) = self.active_string.take() {
                            self.pending_string = Some(active);
                        }
                    }
                    _ => {}
                }
            }
            return Ok(false);
        }

        if self.literal.is_some() {
            let finished = byte.is_ascii_whitespace() || matches!(byte, b',' | b'}' | b']');
            if finished {
                self.finish_literal()?;
                if byte.is_ascii_whitespace() {
                    if let Some(item) = &mut self.item {
                        item.push(byte);
                    }
                    return Ok(false);
                }
            } else {
                let literal = self.literal.as_mut().expect("literal checked above");
                if literal.len() >= MAX_LITERAL_BYTES {
                    return Err(self.error("oversized scalar value"));
                }
                literal.push(byte);
                return Ok(false);
            }
        }

        if byte.is_ascii_whitespace() {
            self.push_item_byte(byte);
            return Ok(false);
        }

        self.resolve_pending_string(byte)?;

        if self.can_capture_literal(byte) {
            self.literal = Some(vec![byte]);
            return Ok(false);
        }

        if byte == b'"' {
            self.push_item_byte(byte);
            self.in_string = true;
            self.escaped = false;
            if self.item.is_none() && self.at_top_level() {
                self.active_string = Some(vec![byte]);
            }
            return Ok(false);
        }

        if self.in_items {
            if self.item.is_some() {
                return self.feed_item_byte(byte);
            }
            if byte == b'{' && self.obj_depth == 1 && self.arr_depth == self.items_arr_depth {
                let item = self.spare_item.take().unwrap_or_default();
                self.item = Some(item);
                self.item_overflow = false;
                self.item_deferred = true;
                self.item_start = self.offset;
                self.obj_depth = self.obj_depth.saturating_add(1);
                return Ok(false);
            }
            if byte == b']' && self.arr_depth == self.items_arr_depth {
                self.arr_depth = self.arr_depth.saturating_sub(1);
                self.in_items = false;
                self.current_key = None;
                return Ok(false);
            }
        }

        match byte {
            b'{' => {
                self.obj_depth = self.obj_depth.saturating_add(1);
            }
            b'}' => {
                self.obj_depth = self.obj_depth.saturating_sub(1);
                if self.obj_depth == 0 {
                    self.current_key = None;
                }
            }
            b'[' => {
                if !self.in_items
                    && self.obj_depth == 1
                    && self.arr_depth == 0
                    && self.current_key.as_deref() == Some("items")
                {
                    self.in_items = true;
                    self.saw_items = true;
                    self.items_arr_depth = self.arr_depth.saturating_add(1);
                }
                self.arr_depth = self.arr_depth.saturating_add(1);
            }
            b']' => {
                self.arr_depth = self.arr_depth.saturating_sub(1);
            }
            _ => {}
        }
        Ok(false)
    }

    fn at_top_level(&self) -> bool {
        !self.in_items && self.obj_depth == 1 && self.arr_depth == 0
    }

    fn resolve_pending_string(&mut self, byte: u8) -> Result<(), MessageParseError> {
        let Some(raw) = self.pending_string.take() else {
            return Ok(());
        };
        let text: String =
            serde_json::from_slice(&raw).map_err(|_| self.error("invalid top-level string"))?;
        if byte == b':' {
            self.current_key = Some(text);
        } else {
            if self.current_key.as_deref() == Some("end_cursor") {
                self.end_cursor = Some(text);
            }
            self.current_key = None;
        }
        Ok(())
    }

    fn can_capture_literal(&self, byte: u8) -> bool {
        if !self.at_top_level() || !matches!(byte, b't' | b'f' | b'n' | b'0'..=b'9') {
            return false;
        }
        matches!(
            self.current_key.as_deref(),
            Some("end_cursor") | Some("has_next_page") | Some("total")
        )
    }

    fn finish_literal(&mut self) -> Result<(), MessageParseError> {
        let Some(raw) = self.literal.take() else {
            return Ok(());
        };
        let key = self.current_key.clone();
        match key.as_deref() {
            Some("has_next_page") => {
                self.has_next_page = match raw.as_slice() {
                    b"true" => true,
                    b"false" => false,
                    _ => return Err(self.error("invalid has_next_page value")),
                };
            }
            Some("total") => {
                self.total = if raw.as_slice() == b"null" {
                    None
                } else {
                    let text =
                        std::str::from_utf8(&raw).map_err(|_| self.error("invalid total value"))?;
                    Some(
                        text.parse::<u64>()
                            .map_err(|_| self.error("invalid total value"))?,
                    )
                };
            }
            Some("end_cursor") if raw.as_slice() != b"null" => {
                return Err(self.error("invalid end_cursor value"));
            }
            _ => {}
        }
        self.current_key = None;
        Ok(())
    }

    fn feed_item_byte(&mut self, byte: u8) -> Result<bool, MessageParseError> {
        self.push_item_byte(byte);
        match byte {
            b'{' => {
                self.obj_depth = self.obj_depth.saturating_add(1);
            }
            b'}' => {
                self.obj_depth = self.obj_depth.saturating_sub(1);
                if self.obj_depth == 1 {
                    return Ok(true);
                }
            }
            b'[' => {
                self.arr_depth = self.arr_depth.saturating_add(1);
            }
            b']' => {
                self.arr_depth = self.arr_depth.saturating_sub(1);
            }
            _ => {}
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_in_chunks(page: &str, chunk: usize, tail: &mut MessageTail) -> MessagePageMetadata {
        let mut parser = MessagePageParser::new();
        for bytes in page.as_bytes().chunks(chunk) {
            parser.feed(bytes, tail).unwrap();
        }
        parser.finish().unwrap()
    }

    #[test]
    fn parses_messages_and_metadata_across_chunk_boundaries() {
        let page = r#"{
            "items": [
                {"event_id":"e1","source":"user","message":"hello } [ \"items\" world","created_at":10,"username":"u"},
                {"event_id":"e2","source":"devin","message":"escaped \\n and \"quote\"","created_at":11}
            ],
            "has_next_page": true,
            "end_cursor": "cursor-1",
            "total": 2
        }"#;
        for chunk in [1, 3, 7, 64, 4096] {
            let mut tail = MessageTail::default();
            let metadata = parse_in_chunks(page, chunk, &mut tail);
            assert_eq!(metadata.end_cursor.as_deref(), Some("cursor-1"));
            assert!(metadata.has_next_page);
            assert_eq!(metadata.total, Some(2));
            assert_eq!(metadata.items_seen, 2);
            let messages: Vec<_> = tail.messages().collect();
            assert_eq!(messages.len(), 2);
            assert_eq!(messages[0].source, MessageSource::User);
            assert!(messages[0].text.contains("hello"));
            assert_eq!(messages[1].created_at, 11);
        }
    }

    #[test]
    fn seen_ring_is_bounded_near_one_overlap_page() {
        let tail = MessageTail::default();
        assert_eq!(tail.max_seen_ids, 256);
    }

    #[test]
    fn retired_slot_pool_bounds_and_shrinks_reused_capacity() {
        let large = "x".repeat(4096);
        let mut tail = MessageTail::with_message_limit(2, 8192, 4096);
        tail.push("large-one", MessageSource::Devin, &large, 1);
        tail.push("large-two", MessageSource::Devin, &large, 2);
        tail.push("large-three", MessageSource::Devin, &large, 3);
        assert!(tail.retired_capacity <= 8192);

        tail.push("small", MessageSource::Devin, "x", 4);
        let small = tail
            .messages()
            .find(|message| message.event_id == "small")
            .unwrap();
        assert!(small.text.capacity() < 512);
    }

    #[test]
    fn pages_must_contain_an_items_array() {
        let mut parser = MessagePageParser::new();
        let mut tail = MessageTail::default();
        parser
            .feed(br#"{"has_next_page":false,"end_cursor":null}"#, &mut tail)
            .unwrap();
        assert!(
            parser
                .finish()
                .is_err_and(|error| error.message.contains("items array"))
        );
    }

    #[test]
    fn oversized_message_objects_are_bounded_and_reported() {
        let huge_message = "x".repeat(MAX_MESSAGE_OBJECT_BYTES * 2);
        let page = format!(
            r#"{{"items":[{{"event_id":"huge","source":"devin","message":"{huge_message}","created_at":10}}],"has_next_page":false}}"#
        );
        let mut parser = MessagePageParser::new();
        let mut tail = MessageTail::default();
        let split = page.len() / 2;
        parser.feed(&page.as_bytes()[..split], &mut tail).unwrap();
        assert!(
            parser
                .item
                .as_ref()
                .map(|item| item.len() <= MAX_MESSAGE_OBJECT_BYTES)
                .unwrap_or(false)
        );
        parser.feed(&page.as_bytes()[split..], &mut tail).unwrap();
        let metadata = parser.finish().unwrap();
        assert_eq!(metadata.items_seen, 1);
        assert_eq!(metadata.oversized_items, 1);
        assert!(tail.is_empty());
    }

    #[test]
    fn oversized_single_chunk_objects_are_reported_without_copying() {
        let huge_message = "x".repeat(MAX_MESSAGE_OBJECT_BYTES * 2);
        let page = format!(
            r#"{{"items":[{{"event_id":"huge","source":"devin","message":"{huge_message}","created_at":10}}],"has_next_page":false}}"#
        );
        let mut parser = MessagePageParser::new();
        let mut tail = MessageTail::default();
        parser.feed(page.as_bytes(), &mut tail).unwrap();
        let metadata = parser.finish().unwrap();
        assert_eq!(metadata.items_seen, 1);
        assert_eq!(metadata.oversized_items, 1);
        assert!(tail.is_empty());
    }

    #[test]
    fn oversized_top_level_strings_are_rejected_without_unbounded_capture() {
        let cursor = "x".repeat(MAX_METADATA_STRING_BYTES * 2);
        let page = format!(r#"{{"items":[],"end_cursor":"{cursor}","has_next_page":false}}"#);
        let mut parser = MessagePageParser::new();
        let mut tail = MessageTail::default();
        assert!(
            parser
                .feed(page.as_bytes(), &mut tail)
                .is_err_and(|error| error.message.contains("oversized top-level string"))
        );
    }

    #[test]
    fn tail_is_bounded_and_deduplicates_overlapping_pages() {
        let mut tail = MessageTail::with_message_limit(2, 1024, 1024);
        assert!(tail.push("e1", MessageSource::User, "one", 1));
        assert!(tail.push("e2", MessageSource::Devin, "two", 2));
        assert!(!tail.push("e1", MessageSource::User, "one again", 1));
        assert!(tail.push("e3", MessageSource::Devin, "three", 3));
        let ids: Vec<_> = tail
            .messages()
            .map(|message| message.event_id.as_str())
            .collect();
        assert_eq!(ids, ["e2", "e3"]);
        assert_eq!(tail.stats().duplicate_messages, 1);
    }

    #[test]
    fn long_messages_are_clipped_before_copying_to_the_tail() {
        let mut tail = MessageTail::with_message_limit(4, 1024, 5);
        assert!(tail.push("e1", MessageSource::Devin, "123456789", 1));
        assert_eq!(tail.latest().unwrap().text, "12345");
    }

    #[test]
    fn live_messages_update_after_evictions_and_snapshots_recover() {
        let mut tail = MessageTail::with_message_limit(2, 1024, 1024);
        assert!(tail.append_live("e1", MessageSource::Devin, "one", 1));
        assert!(tail.append_live("e2", MessageSource::Devin, "two", 2));
        assert!(tail.append_live("e3", MessageSource::Devin, "three", 3));
        assert!(tail.append_live("e2", MessageSource::Devin, "-more", 4));
        assert_eq!(
            tail.messages()
                .find(|message| message.event_id == "e2")
                .map(|message| message.text.as_str()),
            Some("two-more")
        );
        assert!(!tail.append_live("e1", MessageSource::Devin, "-suffix", 5));
        assert!(tail.replace_live("e1", MessageSource::Devin, "complete", 6));
        let messages: Vec<_> = tail
            .messages()
            .map(|message| (message.event_id.as_str(), message.text.as_str()))
            .collect();
        assert_eq!(messages, [("e3", "three"), ("e1", "complete")]);
    }

    #[test]
    fn cache_set_preserves_keyed_lookup_after_swap_removal() {
        let mut caches = CloudWorkerCacheSet::default();
        for index in 0..4 {
            caches.ensure(&format!("devin-{index}"));
        }
        assert!(caches.remove("devin-1").is_some());
        assert!(caches.get("devin-1").is_none());
        for index in [0, 2, 3] {
            assert!(caches.get(&format!("devin-{index}")).is_some());
        }
        assert_eq!(caches.len(), 3);
    }

    #[test]
    fn cache_set_shares_one_session_id_allocation_with_its_index() {
        let mut caches = CloudWorkerCacheSet::default();
        caches.ensure("devin-shared");
        let stored = caches.workers()[0].0.clone();
        assert!(
            caches
                .indices
                .keys()
                .any(|indexed| Arc::ptr_eq(indexed, &stored))
        );
    }

    #[test]
    fn cache_set_indexes_changed_targets_without_duplicating_workers() {
        let mut caches = CloudWorkerCacheSet::default();
        let snapshot = WorkerStatusSnapshot {
            updated_at: 10,
            status: DevinSessionStatus::Running,
            status_detail: None,
        };
        let targets = caches.targets_for_changed(vec![("devin-one".into(), snapshot)]);
        assert_eq!(targets.len(), 1);
        drop(targets);
        caches.ensure("devin-one");
        assert_eq!(caches.len(), 1);
        assert!(caches.get("devin-one").is_some());
    }

    #[test]
    fn inactive_message_sync_releases_hidden_reuse_capacity() {
        let mut cache = CloudWorkerCache::new(MessageTail::with_message_limit(2, 4096, 1024));
        for index in 0..3 {
            cache.tail_mut().push(
                &format!("event-{index}"),
                MessageSource::Devin,
                &"x".repeat(1024),
                index as i64,
            );
        }
        assert!(cache.tail.retired_capacity > 0);
        let snapshot = WorkerStatusSnapshot {
            updated_at: 10,
            status: DevinSessionStatus::Running,
            status_detail: Some(DevinSessionStatusDetail::Finished),
        };
        cache.begin_session_sync(snapshot);
        cache.finish_message_sync();
        assert_eq!(cache.tail.retired_capacity, 0);
        assert!(cache.tail.messages().all(|message| {
            message.event_id.capacity() < 256 && message.text.capacity() <= message.text.len()
        }));
    }

    #[test]
    fn cache_skips_message_sync_for_an_unchanged_status_fingerprint() {
        let mut cache = CloudWorkerCache::default();
        let snapshot = WorkerStatusSnapshot {
            updated_at: 10,
            status: DevinSessionStatus::Running,
            status_detail: Some(DevinSessionStatusDetail::Working),
        };
        assert!(cache.begin_session_sync(snapshot));
        cache.finish_message_sync();
        assert!(!cache.begin_session_sync(snapshot));
        let same_timestamp_detail_change = WorkerStatusSnapshot {
            status_detail: Some(DevinSessionStatusDetail::WaitingForUser),
            ..snapshot
        };
        assert!(cache.begin_session_sync(same_timestamp_detail_change));
        cache.finish_message_sync();
        assert!(!cache.begin_session_sync(same_timestamp_detail_change));
        let changed = WorkerStatusSnapshot {
            updated_at: 11,
            ..snapshot
        };
        assert!(cache.begin_session_sync(changed));
    }
}

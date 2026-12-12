use crate::model::{Event, PaneId, SessionId, WindowId};
use crate::wire::{self, Frame};
use bytes::Bytes;
use hashbrown::HashMap;
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufRead as _, BufReader, BufWriter, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const EVENT_JOURNAL_CAPACITY: usize = 4096;
pub const EVENT_JOURNAL_MEMORY_BYTES: usize = 16 * 1024 * 1024;
const EVENT_JOURNAL_READ_BYTES: u64 = 32 * 1024 * 1024;
const MIN_BYTE_RETAINED_EVENTS: usize = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EventJournalOptions {
    pub capacity_events: usize,
    pub capacity_bytes: usize,
}

impl Default for EventJournalOptions {
    fn default() -> Self {
        Self {
            capacity_events: EVENT_JOURNAL_CAPACITY,
            capacity_bytes: EVENT_JOURNAL_MEMORY_BYTES,
        }
    }
}

impl EventJournalOptions {
    pub fn validate(self) -> Result<(), String> {
        if self.capacity_events == 0 {
            return Err("event journal event capacity must be at least 1".into());
        }
        if self.capacity_bytes == 0 {
            return Err("event journal byte capacity must be at least 1".into());
        }
        Ok(())
    }
}

pub fn parse_byte_size(value: &str) -> Result<usize, String> {
    let lower = value.trim().to_ascii_lowercase();
    let factors = [
        ("kib", 1024_usize),
        ("mib", 1024_usize.pow(2)),
        ("gib", 1024_usize.pow(3)),
        ("kb", 1_000_usize),
        ("mb", 1_000_usize.pow(2)),
        ("gb", 1_000_usize.pow(3)),
        ("k", 1024_usize),
        ("m", 1024_usize.pow(2)),
        ("g", 1024_usize.pow(3)),
        ("b", 1_usize),
    ];
    for (suffix, factor) in factors {
        if lower.ends_with(suffix) {
            let digits = lower[..lower.len() - suffix.len()].trim();
            let amount = digits
                .parse::<usize>()
                .map_err(|_| format!("invalid byte size `{value}`"))?;
            let bytes = amount
                .checked_mul(factor)
                .ok_or_else(|| format!("byte size `{value}` is too large"))?;
            if bytes == 0 {
                return Err("byte size must be at least 1".into());
            }
            return Ok(bytes);
        }
    }
    let bytes = lower
        .parse::<usize>()
        .map_err(|_| format!("invalid byte size `{value}`"))?;
    if bytes == 0 {
        return Err("byte size must be at least 1".into());
    }
    Ok(bytes)
}

pub fn parse_nonzero_usize(value: &str) -> Result<usize, String> {
    let parsed = value
        .parse::<usize>()
        .map_err(|_| format!("invalid integer `{value}`"))?;
    if parsed == 0 {
        return Err("value must be at least 1".into());
    }
    Ok(parsed)
}

#[derive(Clone, Debug)]
pub struct EventJournalEntry {
    pub sequence: u64,
    pub kind: Arc<str>,
    pub session: Option<Arc<SessionId>>,
    pub window: Option<Arc<WindowId>>,
    pub pane: Option<Arc<PaneId>>,
    pub frame: Frame,
    memory_bytes: usize,
}

trait InternedMemory {
    fn interned_memory_bytes(&self) -> usize;
}

macro_rules! impl_id_interned_memory {
    ($($ty:ty),* $(,)?) => {
        $(
            impl InternedMemory for $ty {
                fn interned_memory_bytes(&self) -> usize {
                    2 * size_of::<usize>() + size_of::<Self>() + self.as_str().len()
                }
            }
        )*
    };
}

impl_id_interned_memory!(SessionId, WindowId, PaneId);

impl InternedMemory for str {
    fn interned_memory_bytes(&self) -> usize {
        3 * size_of::<usize>() + self.len()
    }
}

#[derive(Debug, Default)]
struct IdInterner<T> {
    values: HashMap<Arc<T>, usize>,
    memory_bytes: usize,
}

impl<T> IdInterner<T>
where
    T: Clone + Eq + std::hash::Hash + InternedMemory,
{
    fn interned_bytes(value: &T) -> usize {
        size_of::<Arc<T>>() + size_of::<usize>() + value.interned_memory_bytes()
    }

    fn intern(&mut self, value: &T) -> (Arc<T>, usize) {
        if let Some((existing, references)) = self.values.get_key_value_mut(value) {
            *references += 1;
            return (Arc::clone(existing), 0);
        }
        let value = Arc::new(value.clone());
        let added = Self::interned_bytes(&value);
        self.values.insert(Arc::clone(&value), 1);
        self.memory_bytes += added;
        (value, added)
    }

    fn release(&mut self, value: &T) -> usize {
        let remove = if let Some(references) = self.values.get_mut(value) {
            debug_assert!(*references > 0);
            *references = references.saturating_sub(1);
            *references == 0
        } else {
            false
        };
        if !remove {
            return 0;
        }
        if let Some((value, _)) = self.values.remove_entry(value) {
            let removed = Self::interned_bytes(&value);
            self.memory_bytes = self.memory_bytes.saturating_sub(removed);
            return removed;
        }
        0
    }
}

#[derive(Debug, Default)]
struct KindInterner {
    values: HashMap<Arc<str>, usize>,
    memory_bytes: usize,
}

impl KindInterner {
    fn interned_bytes(value: &str) -> usize {
        size_of::<Arc<str>>() + size_of::<usize>() + value.interned_memory_bytes()
    }

    fn intern(&mut self, value: &str) -> (Arc<str>, usize) {
        if let Some((existing, references)) = self.values.get_key_value_mut(value) {
            *references += 1;
            return (Arc::clone(existing), 0);
        }
        let value: Arc<str> = value.into();
        let added = Self::interned_bytes(&value);
        self.values.insert(Arc::clone(&value), 1);
        self.memory_bytes += added;
        (value, added)
    }

    fn release(&mut self, value: &str) -> usize {
        let remove = if let Some(references) = self.values.get_mut(value) {
            debug_assert!(*references > 0);
            *references = references.saturating_sub(1);
            *references == 0
        } else {
            false
        };
        if !remove {
            return 0;
        }
        if let Some((value, _)) = self.values.remove_entry(value) {
            let removed = Self::interned_bytes(&value);
            self.memory_bytes = self.memory_bytes.saturating_sub(removed);
            return removed;
        }
        0
    }
}

#[derive(Clone, Debug)]
pub struct EventJournalSync {
    pub entries: Vec<EventJournalEntry>,
    pub oldest_sequence: u64,
    pub latest_sequence: u64,
    pub reset: bool,
}

#[derive(serde::Deserialize)]
struct JournalHeader {
    journal_id: String,
}

struct JournalStorage {
    writer: File,
    entries: usize,
    bytes: u64,
}

fn encode_journal_event(event: &Event) -> std::io::Result<(Frame, Bytes)> {
    let mut payload = Vec::with_capacity(256);
    serde_json::to_writer(&mut payload, event)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    payload.push(b'\n');
    payload.shrink_to_fit();
    let record = Bytes::from(payload);
    let frame = Frame {
        kind: wire::FRAME_EVENT,
        payload: record.slice(..record.len() - 1),
    };
    Ok((frame, record))
}

pub struct EventJournal {
    id: String,
    entries: VecDeque<EventJournalEntry>,
    next_sequence: u64,
    retained_bytes: usize,
    capacity_events: usize,
    capacity_bytes: usize,
    published_events: u64,
    evicted_events: u64,
    sync_requests: std::cell::Cell<u64>,
    sync_resets: std::cell::Cell<u64>,
    compactions: u64,
    durable_write_errors: u64,
    kinds: KindInterner,
    sessions: IdInterner<SessionId>,
    windows: IdInterner<WindowId>,
    panes: IdInterner<PaneId>,
    path: Option<PathBuf>,
    storage: Option<JournalStorage>,
}

impl EventJournal {
    pub fn in_memory() -> Self {
        Self::with_options(EventJournalOptions::default())
    }

    pub fn with_options(options: EventJournalOptions) -> Self {
        Self::new(options.capacity_events, options.capacity_bytes)
    }

    pub fn open(path: &Path) -> Self {
        Self::open_with_options(path, EventJournalOptions::default())
    }

    pub fn open_with_options(path: &Path, options: EventJournalOptions) -> Self {
        let mut journal = Self::with_options(options);
        journal.load(path);
        journal.published_events = journal.next_sequence.saturating_sub(1);
        journal.evicted_events = journal.oldest_sequence().saturating_sub(1);
        journal.path = Some(path.to_path_buf());
        if let Err(error) = journal.rewrite_storage() {
            journal.durable_write_errors += 1;
            tracingless_eprintln(format_args!(
                "mux event journal persistence disabled: {error}\n"
            ));
        }
        journal
    }

    fn new(capacity_events: usize, capacity_bytes: usize) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            entries: VecDeque::with_capacity(capacity_events.min(EVENT_JOURNAL_CAPACITY)),
            next_sequence: 1,
            retained_bytes: 0,
            capacity_events: capacity_events.max(1),
            capacity_bytes: capacity_bytes.max(1),
            published_events: 0,
            evicted_events: 0,
            sync_requests: std::cell::Cell::new(0),
            sync_resets: std::cell::Cell::new(0),
            compactions: 0,
            durable_write_errors: 0,
            kinds: KindInterner::default(),
            sessions: IdInterner::default(),
            windows: IdInterner::default(),
            panes: IdInterner::default(),
            path: None,
            storage: None,
        }
    }

    fn load(&mut self, path: &Path) {
        let Ok(mut file) = File::open(path) else {
            return;
        };
        let Ok(metadata) = file.metadata() else {
            return;
        };
        let mut header = String::new();
        let _ = BufReader::new((&file).take(4096)).read_line(&mut header);
        if let Ok(header) = serde_json::from_str::<JournalHeader>(header.trim()) {
            self.id = header.journal_id;
        }
        let start = metadata.len().saturating_sub(EVENT_JOURNAL_READ_BYTES);
        if file.seek(SeekFrom::Start(start)).is_err() {
            return;
        }
        let mut bytes = Vec::new();
        if file.read_to_end(&mut bytes).is_err() {
            return;
        }
        let mut lines: &[u8] = &bytes;
        if start > 0 {
            let Some(newline) = lines.iter().position(|byte| *byte == b'\n') else {
                return;
            };
            lines = &lines[newline + 1..];
        }
        for line in lines.split(|byte| *byte == b'\n') {
            if line.is_empty() {
                continue;
            }
            let frame = Frame {
                kind: wire::FRAME_EVENT,
                payload: Bytes::copy_from_slice(line),
            };
            let Ok(event) = frame.parse_json::<Event>() else {
                continue;
            };
            if event.sequence == 0 {
                continue;
            }
            self.next_sequence = self.next_sequence.max(event.sequence.saturating_add(1));
            let entry = self.entry_for(&event, frame);
            self.push_entry(entry);
        }
    }

    pub fn publish(&mut self, mut event: Event) -> std::io::Result<(Event, Frame)> {
        event.sequence = self.next_sequence;
        self.next_sequence = self.next_sequence.saturating_add(1);
        let (frame, record) = encode_journal_event(&event)?;
        let entry = self.entry_for(&event, frame.clone());
        self.push_entry(entry);
        self.published_events += 1;
        self.append_storage(&record);
        Ok((event, frame))
    }

    fn entry_for(&mut self, event: &Event, frame: Frame) -> EventJournalEntry {
        let memory_bytes =
            frame.payload.len() + 1 + size_of::<EventJournalEntry>() + 3 * size_of::<usize>();
        let (kind, kind_bytes) = self.kinds.intern(&event.kind);
        let mut interned_bytes = kind_bytes;
        let session = event.session.as_ref().map(|id| {
            let (id, bytes) = self.sessions.intern(id);
            interned_bytes += bytes;
            id
        });
        let window = event.window.as_ref().map(|id| {
            let (id, bytes) = self.windows.intern(id);
            interned_bytes += bytes;
            id
        });
        let pane = event.pane.as_ref().map(|id| {
            let (id, bytes) = self.panes.intern(id);
            interned_bytes += bytes;
            id
        });
        self.retained_bytes += interned_bytes;
        EventJournalEntry {
            sequence: event.sequence,
            kind,
            session,
            window,
            pane,
            frame,
            memory_bytes,
        }
    }

    fn release_entry(&mut self, entry: &EventJournalEntry) -> usize {
        let mut reclaimed = self.kinds.release(&entry.kind);
        if let Some(session) = entry.session.as_ref() {
            reclaimed += self.sessions.release(session);
        }
        if let Some(window) = entry.window.as_ref() {
            reclaimed += self.windows.release(window);
        }
        if let Some(pane) = entry.pane.as_ref() {
            reclaimed += self.panes.release(pane);
        }
        reclaimed
    }

    fn evict_entry(&mut self) {
        if let Some(evicted) = self.entries.pop_front() {
            self.evicted_events += 1;
            let reclaimed = self.release_entry(&evicted);
            self.retained_bytes = self
                .retained_bytes
                .saturating_sub(evicted.memory_bytes)
                .saturating_sub(reclaimed);
        }
    }

    fn push_entry(&mut self, entry: EventJournalEntry) {
        while !self.entries.is_empty() && self.entries.len() >= self.capacity_events {
            self.evict_entry();
        }
        self.retained_bytes += entry.memory_bytes;
        self.entries.push_back(entry);
        while self.entries.len() > MIN_BYTE_RETAINED_EVENTS
            && self.retained_bytes > self.capacity_bytes
        {
            self.evict_entry();
        }
    }

    fn append_storage(&mut self, record: &Bytes) {
        if self.storage.is_none() {
            return;
        }
        let mut compact = false;
        if let Some(storage) = self.storage.as_mut() {
            if storage.writer.write_all(record).is_err() {
                self.durable_write_errors += 1;
                self.storage = None;
                return;
            }
            storage.entries += 1;
            storage.bytes += record.len() as u64;
            compact = storage.entries > self.capacity_events.saturating_mul(2)
                || storage.bytes > (self.capacity_bytes as u64).saturating_mul(2);
        }
        if compact {
            if self.rewrite_storage().is_err() {
                self.durable_write_errors += 1;
                self.storage = None;
            } else {
                self.compactions += 1;
            }
        }
    }

    fn rewrite_storage(&mut self) -> std::io::Result<()> {
        let Some(path) = self.path.clone() else {
            return Ok(());
        };
        drop(self.storage.take());
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("jsonl.tmp");
        {
            let mut options = OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            let file = options.open(&tmp)?;
            let mut writer = BufWriter::new(file);
            let mut bytes = 0_u64;
            writeln!(writer, "{}", serde_json::json!({ "journal_id": self.id }))?;
            for entry in &self.entries {
                writer.write_all(&entry.frame.payload)?;
                writer.write_all(b"\n")?;
                bytes += entry.frame.payload.len() as u64 + 1;
            }
            writer.flush()?;
            let file = writer
                .into_inner()
                .map_err(std::io::IntoInnerError::into_error)?;
            file.sync_all()?;
            std::fs::rename(&tmp, &path)?;
            let file = OpenOptions::new().append(true).open(&path)?;
            self.storage = Some(JournalStorage {
                writer: file,
                entries: self.entries.len(),
                bytes,
            });
        }
        Ok(())
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn frame_for_sequence(&self, sequence: u64) -> Option<Frame> {
        let first = self.entries.front()?.sequence;
        let last = self.entries.back()?.sequence;
        if sequence < first || sequence > last {
            return None;
        }
        let index = usize::try_from(sequence - first).ok()?;
        self.entries
            .get(index)
            .filter(|entry| entry.sequence == sequence)
            .map(|entry| entry.frame.clone())
    }

    pub fn sync_after(&self, after_sequence: u64) -> EventJournalSync {
        self.sync_after_filtered(after_sequence, |_| true)
    }

    pub fn sync_after_filtered(
        &self,
        after_sequence: u64,
        include: impl Fn(&EventJournalEntry) -> bool,
    ) -> EventJournalSync {
        let oldest_sequence = self
            .entries
            .front()
            .map_or(self.next_sequence, |entry| entry.sequence);
        let latest_sequence = self.entries.back().map_or_else(
            || self.next_sequence.saturating_sub(1),
            |entry| entry.sequence,
        );
        let reset =
            after_sequence < oldest_sequence.saturating_sub(1) || after_sequence > latest_sequence;
        self.sync_requests.set(self.sync_requests.get() + 1);
        if reset {
            self.sync_resets.set(self.sync_resets.get() + 1);
        }
        let mut entries = Vec::new();
        let start_index = after_sequence
            .saturating_add(1)
            .saturating_sub(oldest_sequence) as usize;
        if after_sequence < latest_sequence {
            if start_index < self.entries.len()
                && self
                    .entries
                    .get(start_index)
                    .is_some_and(|entry| entry.sequence == after_sequence.saturating_add(1))
            {
                for index in start_index..self.entries.len() {
                    if let Some(entry) = self.entries.get(index)
                        && include(entry)
                    {
                        entries.push(entry.clone());
                    }
                }
            } else {
                for entry in self.entries.iter().rev() {
                    if entry.sequence <= after_sequence {
                        break;
                    }
                    if include(entry) {
                        entries.push(entry.clone());
                    }
                }
                entries.reverse();
            }
        }
        EventJournalSync {
            entries,
            oldest_sequence,
            latest_sequence,
            reset,
        }
    }

    pub fn oldest_sequence(&self) -> u64 {
        self.entries
            .front()
            .map_or(self.next_sequence, |entry| entry.sequence)
    }

    pub fn latest_sequence(&self) -> u64 {
        self.entries.back().map_or_else(
            || self.next_sequence.saturating_sub(1),
            |entry| entry.sequence,
        )
    }

    pub fn retained_events(&self) -> usize {
        self.entries.len()
    }

    pub fn retained_bytes(&self) -> usize {
        self.retained_bytes
    }

    pub fn capacity_events(&self) -> usize {
        self.capacity_events
    }

    pub fn capacity_bytes(&self) -> usize {
        self.capacity_bytes
    }

    pub fn durable(&self) -> bool {
        self.storage.is_some()
    }

    pub fn published_events(&self) -> u64 {
        self.published_events
    }

    pub fn evicted_events(&self) -> u64 {
        self.evicted_events
    }

    pub fn sync_requests(&self) -> u64 {
        self.sync_requests.get()
    }

    pub fn sync_resets(&self) -> u64 {
        self.sync_resets.get()
    }

    pub fn compactions(&self) -> u64 {
        self.compactions
    }

    pub fn durable_write_errors(&self) -> u64 {
        self.durable_write_errors
    }
}

fn tracingless_eprintln(args: std::fmt::Arguments<'_>) {
    use std::io::Write as _;
    let _ = std::io::stderr().write_fmt(args);
}

pub fn journal_file(root: &Path) -> PathBuf {
    root.join("events.jsonl")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_assigns_monotonic_sequences_and_replays_after_a_cursor() {
        let mut journal = EventJournal::in_memory();
        let (first, _) = journal.publish(Event::new("first")).unwrap();
        let (second, _) = journal.publish(Event::new("second")).unwrap();
        assert_eq!(first.sequence, 1);
        assert_eq!(second.sequence, 2);
        let sync = journal.sync_after(1);
        assert_eq!(sync.entries.len(), 1);
        assert_eq!(sync.entries[0].kind.as_ref(), "second");
        assert!(!sync.reset);
    }

    #[test]
    fn journal_reports_reset_when_the_cursor_is_from_a_lost_tail() {
        let mut journal = EventJournal::in_memory();
        journal.publish(Event::new("retained")).unwrap();
        let sync = journal.sync_after(2);
        assert!(sync.reset);
        assert!(sync.entries.is_empty());
    }

    #[test]
    fn journal_reports_reset_when_the_cursor_is_evicted() {
        let mut journal = EventJournal::new(2, EVENT_JOURNAL_MEMORY_BYTES);
        for index in 0..4 {
            journal
                .publish(Event::new(format!("event-{index}")))
                .unwrap();
        }
        let sync = journal.sync_after(1);
        assert!(sync.reset);
        assert_eq!(sync.oldest_sequence, 3);
        assert_eq!(sync.entries.len(), 2);
    }

    #[test]
    fn journal_byte_cap_evicts_oversized_history() {
        let mut journal = EventJournal::new(4096, 4096);
        for index in 0..10 {
            let mut event = Event::new("large");
            event.data = serde_json::json!({"payload": "x".repeat(1024), "index": index});
            journal.publish(event).unwrap();
        }
        assert!(journal.retained_events() < 10);
        assert!(journal.retained_bytes() <= 4096);
    }

    #[test]
    fn journal_interns_repeated_event_metadata() {
        let mut journal = EventJournal::in_memory();
        let session = SessionId::new();
        let pane = PaneId::new();
        for _ in 0..2 {
            let mut event = Event::new("pane_activity_changed");
            event.session = Some(session.clone());
            event.pane = Some(pane.clone());
            journal.publish(event).unwrap();
        }
        let sync = journal.sync_after(0);
        assert_eq!(sync.entries.len(), 2);
        assert!(Arc::ptr_eq(&sync.entries[0].kind, &sync.entries[1].kind));
        assert!(Arc::ptr_eq(
            sync.entries[0].session.as_ref().unwrap(),
            sync.entries[1].session.as_ref().unwrap()
        ));
        assert!(Arc::ptr_eq(
            sync.entries[0].pane.as_ref().unwrap(),
            sync.entries[1].pane.as_ref().unwrap()
        ));
    }

    #[test]
    fn journal_releases_interned_metadata_as_entries_evict() {
        let mut journal = EventJournal::new(2, EVENT_JOURNAL_MEMORY_BYTES);
        for index in 0..3 {
            let mut event = Event::new(format!("event-{index}"));
            event.session = Some(SessionId::new());
            event.window = Some(WindowId::new());
            event.pane = Some(PaneId::new());
            journal.publish(event).unwrap();
        }
        assert_eq!(journal.kinds.values.len(), 2);
        assert_eq!(journal.sessions.values.len(), 2);
        assert_eq!(journal.windows.values.len(), 2);
        assert_eq!(journal.panes.values.len(), 2);

        let mut event = Event::new("event-3");
        event.session = Some(SessionId::new());
        event.window = Some(WindowId::new());
        event.pane = Some(PaneId::new());
        journal.publish(event).unwrap();
        assert_eq!(journal.kinds.values.len(), 2);
        assert_eq!(journal.sessions.values.len(), 2);
        assert_eq!(journal.windows.values.len(), 2);
        assert_eq!(journal.panes.values.len(), 2);
        assert!(!journal.kinds.values.contains_key("event-0"));
    }

    #[test]
    fn extreme_journal_capacities_do_not_preallocate_or_invalidate_retention() {
        let mut journal = EventJournal::with_options(EventJournalOptions {
            capacity_events: usize::MAX,
            capacity_bytes: usize::MAX,
        });
        assert!(journal.entries.capacity() <= EVENT_JOURNAL_CAPACITY);
        journal.publish(Event::new("retained")).unwrap();
        assert_eq!(journal.retained_events(), 1);

        let mut journal = EventJournal::with_options(EventJournalOptions {
            capacity_events: 0,
            capacity_bytes: 0,
        });
        journal.publish(Event::new("first")).unwrap();
        journal.publish(Event::new("second")).unwrap();
        assert_eq!(journal.capacity_events(), 1);
        assert_eq!(journal.capacity_bytes(), 1);
        assert_eq!(journal.retained_events(), 1);
    }

    #[test]
    fn configured_journal_capacities_are_applied() {
        let mut journal = EventJournal::with_options(EventJournalOptions {
            capacity_events: 2,
            capacity_bytes: EVENT_JOURNAL_MEMORY_BYTES,
        });
        for index in 0..4 {
            journal
                .publish(Event::new(format!("event-{index}")))
                .unwrap();
        }
        assert_eq!(journal.capacity_events(), 2);
        assert_eq!(journal.retained_events(), 2);
        assert_eq!(journal.oldest_sequence(), 3);
    }

    #[test]
    fn byte_sizes_parse_decimal_binary_and_plain_values() {
        assert_eq!(parse_byte_size("4096").unwrap(), 4096);
        assert_eq!(parse_byte_size("4KiB").unwrap(), 4096);
        assert_eq!(parse_byte_size("16MiB").unwrap(), 16 * 1024 * 1024);
        assert_eq!(parse_byte_size("1MB").unwrap(), 1_000_000);
        assert!(parse_byte_size("nope").is_err());
        assert!(parse_byte_size("0").is_err());
        assert!(
            EventJournalOptions {
                capacity_events: 0,
                capacity_bytes: 1,
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn journal_reports_lifecycle_and_sync_stats() {
        let mut journal = EventJournal::new(2, EVENT_JOURNAL_MEMORY_BYTES);
        for index in 0..4 {
            journal
                .publish(Event::new(format!("event-{index}")))
                .unwrap();
        }
        let sync = journal.sync_after(1);
        assert!(sync.reset);
        assert_eq!(journal.published_events(), 4);
        assert_eq!(journal.evicted_events(), 2);
        assert_eq!(journal.sync_requests(), 1);
        assert_eq!(journal.sync_resets(), 1);
        assert_eq!(journal.durable_write_errors(), 0);
    }

    #[test]
    fn journal_id_survives_reopen_and_changes_when_the_file_is_lost() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("events.jsonl");
        let mut journal = EventJournal::open(&path);
        journal.publish(Event::new("kept")).unwrap();
        let id = journal.id().to_string();
        drop(journal);
        let reopened = EventJournal::open(&path);
        assert_eq!(reopened.id(), id);
        assert_eq!(reopened.latest_sequence(), 1);
        drop(reopened);
        std::fs::remove_file(&path).unwrap();
        let lost = EventJournal::open(&path);
        assert_ne!(lost.id(), id);
        assert_eq!(lost.latest_sequence(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn durable_write_errors_are_counted() {
        let mut journal = EventJournal::in_memory();
        let (read, write) = nix::unistd::pipe().unwrap();
        drop(read);
        journal.storage = Some(JournalStorage {
            writer: File::from(write),
            entries: 0,
            bytes: 0,
        });
        journal.publish(Event::new("lost")).unwrap();
        assert_eq!(journal.durable_write_errors(), 1);
        assert!(!journal.durable());
    }

    #[cfg(unix)]
    #[test]
    fn durable_journal_files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("events.jsonl");
        let mut journal = EventJournal::open(&path);
        journal.publish(Event::new("private")).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

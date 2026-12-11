use crate::model::{Event, PaneId, SessionId, WindowId};
use crate::wire::{self, Frame};
use bytes::Bytes;
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const EVENT_JOURNAL_CAPACITY: usize = 4096;
pub const EVENT_JOURNAL_MEMORY_BYTES: usize = 16 * 1024 * 1024;
const EVENT_JOURNAL_READ_BYTES: u64 = 32 * 1024 * 1024;
const MIN_BYTE_RETAINED_EVENTS: usize = 32;

#[derive(Clone, Debug)]
pub struct EventJournalEntry {
    pub sequence: u64,
    pub kind: Arc<str>,
    pub session: Option<SessionId>,
    pub window: Option<WindowId>,
    pub pane: Option<PaneId>,
    pub frame: Frame,
    memory_bytes: usize,
}

impl EventJournalEntry {
    fn new(event: &Event, frame: Frame) -> Self {
        let kind: Arc<str> = event.kind.as_str().into();
        let memory_bytes = frame.payload.len()
            + size_of::<Self>()
            + kind.len()
            + event
                .session
                .as_ref()
                .map_or(0, |id| id.as_str().len() + size_of::<SessionId>())
            + event
                .window
                .as_ref()
                .map_or(0, |id| id.as_str().len() + size_of::<WindowId>())
            + event
                .pane
                .as_ref()
                .map_or(0, |id| id.as_str().len() + size_of::<PaneId>());
        Self {
            sequence: event.sequence,
            kind,
            session: event.session.clone(),
            window: event.window.clone(),
            pane: event.pane.clone(),
            frame,
            memory_bytes,
        }
    }
}

#[derive(Clone, Debug)]
pub struct EventJournalSync {
    pub entries: Vec<EventJournalEntry>,
    pub oldest_sequence: u64,
    pub latest_sequence: u64,
    pub reset: bool,
}

struct JournalStorage {
    writer: BufWriter<File>,
    entries: usize,
    bytes: u64,
}

pub struct EventJournal {
    entries: VecDeque<EventJournalEntry>,
    next_sequence: u64,
    retained_bytes: usize,
    capacity_events: usize,
    capacity_bytes: usize,
    path: Option<PathBuf>,
    storage: Option<JournalStorage>,
}

impl EventJournal {
    pub fn in_memory() -> Self {
        Self::new(EVENT_JOURNAL_CAPACITY, EVENT_JOURNAL_MEMORY_BYTES)
    }

    pub fn open(path: &Path) -> Self {
        let mut journal = Self::new(EVENT_JOURNAL_CAPACITY, EVENT_JOURNAL_MEMORY_BYTES);
        journal.load(path);
        journal.path = Some(path.to_path_buf());
        if let Err(error) = journal.rewrite_storage() {
            tracingless_eprintln(format_args!(
                "mux event journal persistence disabled: {error}\n"
            ));
        }
        journal
    }

    fn new(capacity_events: usize, capacity_bytes: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            next_sequence: 1,
            retained_bytes: 0,
            capacity_events,
            capacity_bytes,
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
            self.next_sequence = self
                .next_sequence
                .max(event.sequence.saturating_add(1));
            self.push_entry(EventJournalEntry::new(&event, frame));
        }
    }

    pub fn publish(&mut self, mut event: Event) -> std::io::Result<(Event, Frame)> {
        event.sequence = self.next_sequence;
        self.next_sequence = self.next_sequence.saturating_add(1);
        let frame = wire::encode_event(&event)?;
        self.push_entry(EventJournalEntry::new(&event, frame.clone()));
        self.append_storage(&frame.payload);
        Ok((event, frame))
    }

    fn push_entry(&mut self, entry: EventJournalEntry) {
        self.retained_bytes += entry.memory_bytes;
        self.entries.push_back(entry);
        while self.entries.len() > self.capacity_events
            || (self.entries.len() > MIN_BYTE_RETAINED_EVENTS
                && self.retained_bytes > self.capacity_bytes)
        {
            if let Some(evicted) = self.entries.pop_front() {
                self.retained_bytes = self.retained_bytes.saturating_sub(evicted.memory_bytes);
            }
        }
    }

    fn append_storage(&mut self, payload: &Bytes) {
        if self.storage.is_none() {
            return;
        }
        let mut compact = false;
        if let Some(storage) = self.storage.as_mut() {
            let result = storage
                .writer
                .write_all(payload)
                .and_then(|()| storage.writer.write_all(b"\n"));
            if result.is_err() || storage.writer.flush().is_err() {
                self.storage = None;
                return;
            }
            storage.entries += 1;
            storage.bytes += payload.len() as u64 + 1;
            compact = storage.entries > self.capacity_events * 2
                || storage.bytes > self.capacity_bytes as u64 * 2;
        }
        if compact && self.rewrite_storage().is_err() {
            self.storage = None;
        }
    }

    fn rewrite_storage(&mut self) -> std::io::Result<()> {
        let Some(path) = self.path.clone() else {
            return Ok(());
        };
        if let Some(mut storage) = self.storage.take() {
            let _ = storage.writer.flush();
        }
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
                writer: BufWriter::new(file),
                entries: self.entries.len(),
                bytes,
            });
        }
        Ok(())
    }

    pub fn flush(&mut self) {
        if let Some(storage) = self.storage.as_mut() {
            let _ = storage.writer.flush();
        }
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
        let entries = self
            .entries
            .iter()
            .filter(|entry| entry.sequence > after_sequence && include(entry))
            .cloned()
            .collect();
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

    #[cfg(unix)]
    #[test]
    fn durable_journal_files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("events.jsonl");
        let mut journal = EventJournal::open(&path);
        journal.publish(Event::new("private")).unwrap();
        journal.flush();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

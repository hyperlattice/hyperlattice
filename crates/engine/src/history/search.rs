use super::{FileFingerprint, Found, MAX_HISTORY_LINE_BYTES, Source, claude, codex, devin};
use chrono::{DateTime, Utc};
use hl_core::{AgentEvent, HistorySearchHit, SessionId, ToolContent};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hasher};
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::path::Path;

const CHECK_WINDOW: u64 = 4096;
const PARALLEL_SEARCH_BYTES: usize = 1024 * 1024;
const SNIPPET_CONTEXT: usize = 48;

pub type SearchHit = HistorySearchHit;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RefreshStats {
    pub unchanged: usize,
    pub appended: usize,
    pub rebuilt: usize,
    pub removed: usize,
    pub retitled: usize,
    pub bytes_read: u64,
}

#[derive(Default)]
pub struct SearchIndex {
    docs: HashMap<SessionId, Doc>,
    dirty: HashSet<SessionId>,
    query_cache: Option<QueryCache>,
}

// Incremental narrowing follows fzf's per-query chunk caches: later keystrokes scan only
// documents that matched the previous prefix, plus anything dirtied since then.
struct QueryCache {
    query: String,
    candidates: HashSet<SessionId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Revision {
    File {
        fingerprint: FileFingerprint,
        offset: u64,
        head: u64,
        boundary: u64,
    },
    Activity(DateTime<Utc>),
    Missing,
}

const FILTER_BITS: usize = 8192;
const FILTER_WORDS: usize = FILTER_BITS / 64;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Text {
    original: String,
    filter: Vec<u64>,
    window: u32,
    window_len: u8,
}

impl Default for Text {
    fn default() -> Self {
        Self {
            original: String::new(),
            filter: vec![0; FILTER_WORDS],
            window: 0,
            window_len: 0,
        }
    }
}

impl Text {
    fn push(&mut self, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        for &byte in text.as_bytes() {
            self.feed(byte);
        }
        self.feed(b'\n');
        self.original.push_str(text);
        self.original.push('\n');
    }

    fn feed(&mut self, byte: u8) {
        let byte = byte.to_ascii_lowercase();
        self.window = ((self.window << 8) | u32::from(byte)) & 0x00ff_ffff;
        self.window_len = (self.window_len + 1).min(3);
        if self.window_len == 3 {
            let mixed = self
                .window
                .wrapping_mul(0x9e37_79b1)
                .rotate_left(13)
                .wrapping_add(0x85eb_ca6b);
            let bit = (mixed as usize) & (FILTER_BITS - 1);
            self.filter[bit / 64] |= 1 << (bit % 64);
        }
    }

    fn could_contain_ascii(&self, query: &str) -> bool {
        if query.len() < 3 || self.len() < query.len() {
            return true;
        }
        let mut window = 0u32;
        let mut window_len = 0u8;
        for &byte in query.as_bytes() {
            window = ((window << 8) | u32::from(byte.to_ascii_lowercase())) & 0x00ff_ffff;
            window_len = (window_len + 1).min(3);
            if window_len == 3 {
                let mixed = window
                    .wrapping_mul(0x9e37_79b1)
                    .rotate_left(13)
                    .wrapping_add(0x85eb_ca6b);
                let bit = (mixed as usize) & (FILTER_BITS - 1);
                if self.filter[bit / 64] & (1 << (bit % 64)) == 0 {
                    return false;
                }
            }
        }
        true
    }

    fn len(&self) -> usize {
        self.original.len()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct CompressedBlock {
    bytes: Vec<u8>,
    len: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
// Ghostty compresses inactive terminal pages; the same tradeoff fits committed
// transcript text, which is write-once and only decompressed for candidate documents.
struct CompressedText {
    blocks: Vec<CompressedBlock>,
    filter: Vec<u64>,
    len: usize,
    tail: [u8; 2],
    tail_len: u8,
}

impl Default for CompressedText {
    fn default() -> Self {
        Self {
            blocks: Vec::new(),
            filter: vec![0; FILTER_WORDS],
            len: 0,
            tail: [0; 2],
            tail_len: 0,
        }
    }
}

impl CompressedText {
    fn from_text(text: Text) -> Self {
        let mut compressed = Self {
            filter: text.filter.clone(),
            ..Self::default()
        };
        compressed.extend_text(text);
        compressed
    }

    fn extend_text(&mut self, text: Text) {
        if text.original.is_empty() {
            return;
        }
        if self.blocks.is_empty() && self.len == 0 {
            self.filter = text.filter;
        } else {
            for (slot, bits) in self.filter.iter_mut().zip(text.filter) {
                *slot |= bits;
            }
        }
        let bytes = text.original.as_bytes();
        if bytes.len() < 2 {
            for &byte in bytes {
                self.push_tail(byte, self.len > 0);
            }
        } else {
            if self.len > 0 {
                for &byte in bytes.iter().take(2) {
                    self.push_tail(byte, true);
                }
            }
            let tail = &bytes[bytes.len() - 2..];
            self.tail = [tail[0].to_ascii_lowercase(), tail[1].to_ascii_lowercase()];
            self.tail_len = 2;
        }
        self.len += text.original.len();
        self.blocks.push(CompressedBlock {
            bytes: lz4_flex::compress_prepend_size(bytes),
            len: text.original.len(),
        });
    }

    fn push_tail(&mut self, byte: u8, insert_trigram: bool) {
        let byte = byte.to_ascii_lowercase();
        if insert_trigram && self.tail_len == 2 {
            insert_filter_trigram(&mut self.filter, self.tail[0], self.tail[1], byte);
        }
        self.tail[0] = self.tail[1];
        self.tail[1] = byte;
        self.tail_len = (self.tail_len + 1).min(2);
    }

    fn len(&self) -> usize {
        self.len
    }

    fn could_contain_ascii(&self, query: &str) -> bool {
        filter_could_contain(&self.filter, self.len, query)
    }

    fn materialize(&self) -> String {
        if self.blocks.len() == 1
            && let Ok(bytes) = lz4_flex::decompress_size_prepended(&self.blocks[0].bytes)
            && bytes.len() == self.blocks[0].len
        {
            return match String::from_utf8(bytes) {
                Ok(text) => text,
                Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
            };
        }
        let mut out = String::with_capacity(self.len);
        for block in &self.blocks {
            if let Ok(bytes) = lz4_flex::decompress_size_prepended(&block.bytes)
                && bytes.len() == block.len
            {
                match String::from_utf8(bytes) {
                    Ok(text) => out.push_str(&text),
                    Err(error) => out.push_str(&String::from_utf8_lossy(error.as_bytes())),
                }
            }
        }
        out
    }
}

fn trigram_hash(a: u8, b: u8, c: u8) -> usize {
    let window = (u32::from(a) << 16) | (u32::from(b) << 8) | u32::from(c);
    (window
        .wrapping_mul(0x9e37_79b1)
        .rotate_left(13)
        .wrapping_add(0x85eb_ca6b) as usize)
        & (FILTER_BITS - 1)
}

fn insert_filter_trigram(filter: &mut [u64], a: u8, b: u8, c: u8) {
    let bit = trigram_hash(a, b, c);
    filter[bit / 64] |= 1 << (bit % 64);
}

fn filter_could_contain(filter: &[u64], len: usize, query: &str) -> bool {
    if query.len() < 3 || len < query.len() {
        return true;
    }
    let mut window = 0u32;
    let mut window_len = 0u8;
    for &byte in query.as_bytes() {
        window = ((window << 8) | u32::from(byte.to_ascii_lowercase())) & 0x00ff_ffff;
        window_len = (window_len + 1).min(3);
        if window_len == 3 {
            let mixed = window
                .wrapping_mul(0x9e37_79b1)
                .rotate_left(13)
                .wrapping_add(0x85eb_ca6b);
            let bit = (mixed as usize) & (FILTER_BITS - 1);
            if filter[bit / 64] & (1 << (bit % 64)) == 0 {
                return false;
            }
        }
    }
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Doc {
    session: SessionId,
    source: Source,
    title: String,
    updated_at: DateTime<Utc>,
    revision: Revision,
    committed: CompressedText,
    pending: Text,
}

enum Plan<'a> {
    Keep,
    Append(&'a Doc, FileFingerprint),
    Rebuild,
}

const SEARCH_INDEX_CACHE_VERSION: u32 = 1;

#[derive(Deserialize)]
struct SearchIndexSnapshot {
    version: u32,
    docs: Vec<Doc>,
}

#[derive(Serialize)]
struct SearchIndexSnapshotRef<'a> {
    version: u32,
    docs: Vec<&'a Doc>,
}

impl SearchIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.docs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }

    pub fn load_cached(path: &Path) -> Option<Self> {
        let bytes = std::fs::read(path).ok()?;
        if bytes.len() > 512 * 1024 * 1024 {
            return None;
        }
        let snapshot: SearchIndexSnapshot = bincode::deserialize(&bytes).ok()?;
        if snapshot.version != SEARCH_INDEX_CACHE_VERSION
            || snapshot.docs.iter().any(|doc| {
                doc.committed.filter.len() != FILTER_WORDS
                    || doc.pending.filter.len() != FILTER_WORDS
            })
        {
            return None;
        }
        Some(Self {
            docs: snapshot
                .docs
                .into_iter()
                .map(|doc| (doc.session, doc))
                .collect(),
            dirty: HashSet::new(),
            query_cache: None,
        })
    }

    pub fn save_cached(&self, path: &Path) {
        let Some(parent) = path.parent() else {
            return;
        };
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
        let snapshot = SearchIndexSnapshotRef {
            version: SEARCH_INDEX_CACHE_VERSION,
            docs: self.docs.values().collect(),
        };
        let Ok(mut temporary) = tempfile::NamedTempFile::new_in(parent) else {
            return;
        };
        let mut writer = std::io::BufWriter::new(&mut temporary);
        if bincode::serialize_into(&mut writer, &snapshot).is_ok()
            && std::io::Write::flush(&mut writer).is_ok()
        {
            drop(writer);
            let _ = temporary.persist(path);
        }
    }

    pub fn refresh(&mut self, found: &[Found]) -> RefreshStats {
        let mut seen = HashSet::with_capacity(found.len());
        let unique: Vec<&Found> = found
            .iter()
            .filter(|found| seen.insert(found.session_id()))
            .collect();
        let removed_before = self.docs.len();
        self.docs.retain(|session, _| seen.contains(session));
        let mut stats = RefreshStats {
            removed: removed_before - self.docs.len(),
            ..RefreshStats::default()
        };
        let docs = &self.docs;
        let updates: Vec<(Option<Doc>, RefreshStats)> = unique
            .par_iter()
            .with_min_len(8)
            .map(|found| {
                let session = found.session_id();
                let existing = docs.get(&session);
                let mut stats = RefreshStats::default();
                let doc = match plan(existing, found) {
                    Plan::Keep => {
                        stats.unchanged = 1;
                        let doc = existing.unwrap();
                        if doc.title != found.title || doc.updated_at != found.updated_at {
                            stats.retitled = 1;
                            Some(retitle(doc.clone(), found))
                        } else {
                            None
                        }
                    }
                    Plan::Append(doc, fingerprint) => {
                        match append(doc, found, fingerprint, &mut stats) {
                            Some(doc) => {
                                stats.appended = 1;
                                Some(doc)
                            }
                            None => {
                                stats.rebuilt = 1;
                                Some(build(found, &mut stats))
                            }
                        }
                    }
                    Plan::Rebuild => {
                        stats.rebuilt = 1;
                        Some(build(found, &mut stats))
                    }
                };
                (doc, stats)
            })
            .collect();
        for (doc, delta) in updates {
            stats.unchanged += delta.unchanged;
            stats.appended += delta.appended;
            stats.rebuilt += delta.rebuilt;
            stats.retitled += delta.retitled;
            stats.bytes_read += delta.bytes_read;
            if let Some(doc) = doc {
                self.dirty.insert(doc.session);
                self.docs.insert(doc.session, doc);
            }
        }
        stats
    }

    pub fn search(&mut self, query: &str, limit: usize) -> Vec<SearchHit> {
        let query = query.trim();
        if query.is_empty() || limit == 0 {
            return Vec::new();
        }
        let matcher = Matcher::new(query);
        let narrowed = self.query_cache.as_ref().is_some_and(|cache| {
            query.len() > cache.query.len() && query.starts_with(&cache.query)
        });
        let docs: Vec<&Doc> = if narrowed {
            let cache = self.query_cache.as_ref().unwrap();
            cache
                .candidates
                .iter()
                .chain(&self.dirty)
                .filter_map(|session| self.docs.get(session))
                .collect()
        } else {
            self.docs.values().collect()
        };
        let total: usize = docs
            .iter()
            .map(|doc| doc.committed.len() + doc.pending.len())
            .sum();
        let mut hits: Vec<SearchHit> = if total >= PARALLEL_SEARCH_BYTES {
            docs.par_iter().filter_map(|doc| matcher.hit(doc)).collect()
        } else {
            docs.iter().filter_map(|doc| matcher.hit(doc)).collect()
        };
        let candidates = hits.iter().map(|hit| hit.session).collect();
        self.query_cache = Some(QueryCache {
            query: query.to_owned(),
            candidates,
        });
        self.dirty.clear();
        hits.sort_by(|a, b| {
            b.title_match
                .cmp(&a.title_match)
                .then(b.updated_at.cmp(&a.updated_at))
                .then(a.session.cmp(&b.session))
        });
        hits.truncate(limit);
        hits
    }
}

pub fn search_uncached(found: &[Found], query: &str, limit: usize) -> Vec<SearchHit> {
    let mut index = SearchIndex::new();
    index.refresh(found);
    index.search(query, limit)
}

fn retitle(mut doc: Doc, found: &Found) -> Doc {
    doc.title = found.title.clone();
    doc.updated_at = found.updated_at;
    doc
}

fn plan<'a>(existing: Option<&'a Doc>, found: &Found) -> Plan<'a> {
    let Some(doc) = existing.filter(|doc| doc.source == found.source) else {
        return Plan::Rebuild;
    };
    match (&found.source, &doc.revision) {
        (Source::Devin { .. }, Revision::Activity(at)) if *at == found.updated_at => Plan::Keep,
        (Source::Codex(path) | Source::Claude(path), Revision::File { fingerprint, .. }) => {
            match FileFingerprint::at(path) {
                Some(current) if current == *fingerprint => Plan::Keep,
                Some(current) => Plan::Append(doc, current),
                None => Plan::Rebuild,
            }
        }
        (Source::Codex(path) | Source::Claude(path), Revision::Missing)
            if FileFingerprint::at(path).is_none() =>
        {
            Plan::Keep
        }
        _ => Plan::Rebuild,
    }
}

fn empty_doc(found: &Found, revision: Revision) -> Doc {
    Doc {
        session: found.session_id(),
        source: found.source.clone(),
        title: found.title.clone(),
        updated_at: found.updated_at,
        revision,
        committed: CompressedText::default(),
        pending: Text::default(),
    }
}

fn build(found: &Found, stats: &mut RefreshStats) -> Doc {
    match &found.source {
        Source::Devin { db, id } => {
            let mut doc = empty_doc(found, Revision::Activity(found.updated_at));
            if let Ok(builder) = devin::load(db, id) {
                let mut committed = Text::default();
                push_events(&mut committed, &builder.events);
                doc.committed = CompressedText::from_text(committed);
            }
            doc
        }
        Source::Codex(path) | Source::Claude(path) => {
            let Some(fingerprint) = FileFingerprint::at(path) else {
                return empty_doc(found, Revision::Missing);
            };
            let mut doc = empty_doc(found, Revision::Missing);
            match index_file(&found.source, path) {
                Some((committed, pending, consumed, read)) => {
                    stats.bytes_read += read as u64;
                    doc.committed = CompressedText::from_text(committed);
                    doc.pending = pending;
                    let offset = consumed as u64;
                    let head_end = offset.min(CHECK_WINDOW);
                    let boundary_start = offset.saturating_sub(CHECK_WINDOW);
                    let head = file_window_hash(path, 0, head_end);
                    let boundary = file_window_hash(path, boundary_start, offset);
                    if let (Some(head), Some(boundary)) = (head, boundary) {
                        stats.bytes_read += head_end + (offset - boundary_start);
                        doc.revision = Revision::File {
                            fingerprint,
                            offset,
                            head,
                            boundary,
                        };
                    }
                }
                None => doc.revision = Revision::Missing,
            }
            doc
        }
    }
}

fn append(
    doc: &Doc,
    found: &Found,
    fingerprint: FileFingerprint,
    stats: &mut RefreshStats,
) -> Option<Doc> {
    let (Source::Codex(path) | Source::Claude(path)) = &found.source else {
        return None;
    };
    let Revision::File {
        offset,
        head,
        boundary,
        ..
    } = doc.revision
    else {
        return None;
    };
    if fingerprint.len < offset {
        return None;
    }
    let head_end = offset.min(CHECK_WINDOW);
    let boundary_start = offset.saturating_sub(CHECK_WINDOW);
    let mut file = std::fs::File::open(path).ok()?;
    let mut window = vec![0; head_end as usize];
    file.read_exact(&mut window).ok()?;
    stats.bytes_read += head_end;
    if window_hash(&window, 0, head_end) != head {
        return None;
    }
    if offset > head_end {
        let mut window = vec![0; (offset - boundary_start) as usize];
        file.seek(SeekFrom::Start(boundary_start)).ok()?;
        file.read_exact(&mut window).ok()?;
        stats.bytes_read += window.len() as u64;
        if window_hash(&window, 0, window.len() as u64) != boundary {
            return None;
        }
    }
    let mut tail = Vec::with_capacity((fingerprint.len - offset) as usize);
    file.seek(SeekFrom::Start(offset)).ok()?;
    file.take(fingerprint.len - offset)
        .read_to_end(&mut tail)
        .ok()?;
    stats.bytes_read += tail.len() as u64;
    let (committed, pending, consumed) = index_lines(&found.source, &tail);
    let mut next = retitle(doc.clone(), found);
    next.committed.extend_text(committed);
    next.pending = pending;
    let new_offset = offset + consumed as u64;
    let boundary = if consumed as u64 >= CHECK_WINDOW {
        window_hash(
            &tail[..consumed],
            consumed as u64 - CHECK_WINDOW,
            consumed as u64,
        )
    } else {
        let start = new_offset.saturating_sub(CHECK_WINDOW);
        let mut window = vec![0; (new_offset - start) as usize];
        let mut reader = std::fs::File::open(path).ok()?;
        reader.seek(SeekFrom::Start(start)).ok()?;
        reader.read_exact(&mut window).ok()?;
        stats.bytes_read += window.len() as u64;
        window_hash(&window, 0, window.len() as u64)
    };
    let head = if new_offset == offset || offset >= CHECK_WINDOW {
        head
    } else {
        let end = new_offset.min(CHECK_WINDOW);
        let mut window = vec![0; end as usize];
        let mut reader = std::fs::File::open(path).ok()?;
        reader.read_exact(&mut window).ok()?;
        stats.bytes_read += end;
        window_hash(&window, 0, end)
    };
    next.revision = Revision::File {
        fingerprint,
        offset: new_offset,
        head,
        boundary,
    };
    Some(next)
}

// Stream lines instead of mapping or loading whole transcripts, matching ripgrep's
// default searcher behavior and bounding memory for very large single files.
fn index_file(source: &Source, path: &Path) -> Option<(Text, Text, usize, usize)> {
    let file = std::fs::File::open(path).ok()?;
    let mut reader = std::io::BufReader::with_capacity(256 * 1024, file);
    let mut line = Vec::new();
    let mut too_long = false;
    let mut committed = Text::default();
    let mut pending = Text::default();
    let mut consumed = 0usize;
    let mut read = 0usize;
    loop {
        let step = {
            let buffer = reader.fill_buf().ok()?;
            if buffer.is_empty() {
                break;
            }
            if let Some(end) = memchr::memchr(b'\n', buffer) {
                if line.is_empty() {
                    if !too_long {
                        index_line(source, &buffer[..end], &mut committed);
                    }
                } else {
                    if !too_long && line.len() + end <= MAX_HISTORY_LINE_BYTES {
                        line.extend_from_slice(&buffer[..end]);
                        index_line(source, &line, &mut committed);
                    }
                    line.clear();
                }
                too_long = false;
                (end + 1, true)
            } else {
                if !too_long {
                    if line.len() + buffer.len() > MAX_HISTORY_LINE_BYTES {
                        too_long = true;
                        line.clear();
                    } else {
                        line.extend_from_slice(buffer);
                    }
                }
                (buffer.len(), false)
            }
        };
        reader.consume(step.0);
        read += step.0;
        if step.1 {
            consumed += step.0;
        }
    }
    if !line.is_empty() && !too_long {
        index_line(source, &line, &mut pending);
    }
    Some((committed, pending, consumed, read))
}

fn file_window_hash(path: &Path, start: u64, end: u64) -> Option<u64> {
    let mut file = std::fs::File::open(path).ok()?;
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = vec![0; end.saturating_sub(start) as usize];
    file.read_exact(&mut bytes).ok()?;
    Some(window_hash(&bytes, 0, bytes.len() as u64))
}

fn window_hash(bytes: &[u8], start: u64, end: u64) -> u64 {
    let mut hasher = DefaultHasher::new();
    hasher.write(&bytes[start as usize..end as usize]);
    hasher.write_u64(end - start);
    hasher.finish()
}

fn index_lines(source: &Source, bytes: &[u8]) -> (Text, Text, usize) {
    let consumed = memchr::memrchr(b'\n', bytes).map_or(0, |index| index + 1);
    let mut committed = Text::default();
    for line in bytes[..consumed].split(|byte| *byte == b'\n') {
        index_line(source, line, &mut committed);
    }
    let mut pending = Text::default();
    index_line(source, &bytes[consumed..], &mut pending);
    (committed, pending, consumed)
}

fn index_line(source: &Source, line: &[u8], out: &mut Text) {
    if line.is_empty() || line.len() > MAX_HISTORY_LINE_BYTES {
        return;
    }
    let markers: &[&str] = match source {
        Source::Codex(_) => &["\"response_item\""],
        Source::Claude(_) => &["\"user\"", "\"assistant\""],
        Source::Devin { .. } => return,
    };
    let Ok(line) = std::str::from_utf8(line) else {
        return;
    };
    if !markers.iter().any(|marker| line.contains(marker)) {
        return;
    }
    let builder = match source {
        Source::Codex(_) => {
            let Ok(entry): Result<codex::Record, _> = serde_json::from_str(line) else {
                return;
            };
            codex::build(std::iter::once(entry))
        }
        Source::Claude(_) => {
            let Ok(entry): Result<serde_json::Value, _> = serde_json::from_str(line) else {
                return;
            };
            claude::build(std::iter::once(entry))
        }
        Source::Devin { .. } => return,
    };
    push_events(out, &builder.finish());
}

fn push_events(out: &mut Text, events: &[AgentEvent]) {
    for event in events {
        match event {
            AgentEvent::UserMessage(text)
            | AgentEvent::TextDelta(text)
            | AgentEvent::ThoughtDelta(text) => out.push(text),
            AgentEvent::ToolCall(call) => {
                out.push(&call.title);
                push_content(out, &call.content);
            }
            AgentEvent::ToolUpdate(update) => {
                if let Some(title) = &update.title {
                    out.push(title);
                }
                if let Some(content) = &update.content {
                    push_content(out, content);
                }
            }
            _ => {}
        }
    }
}

fn push_content(out: &mut Text, content: &[ToolContent]) {
    for part in content {
        match part {
            ToolContent::Text(text) => out.push(text),
            ToolContent::Terminal(terminal) => {
                out.push(&terminal.command);
                out.push(&terminal.output);
            }
            ToolContent::Diff(diff) => {
                if let Some(old) = &diff.old_text {
                    out.push(old);
                }
                out.push(&diff.new_text);
            }
        }
    }
}

enum Matcher {
    Ascii {
        query: String,
        finder: Box<memchr::memmem::Finder<'static>>,
    },
    Unicode(String),
}

impl Matcher {
    fn new(query: &str) -> Self {
        if query.is_ascii() {
            let query = query.to_ascii_lowercase();
            let finder = Box::new(memchr::memmem::Finder::new(query.as_bytes()).into_owned());
            Self::Ascii { query, finder }
        } else {
            Self::Unicode(query.to_lowercase())
        }
    }

    fn hit(&self, doc: &Doc) -> Option<SearchHit> {
        let (title_match, snippet, matches) = match self {
            Self::Ascii { query, finder } => {
                let title_match = doc.title.to_ascii_lowercase().contains(query);
                let mut matches = 0;
                let mut first_snippet = None;
                let mut scan = |original: &str| {
                    let folded = original.to_ascii_lowercase();
                    let mut first = None;
                    let mut offset = 0;
                    while let Some(found) = finder.find(&folded.as_bytes()[offset..]) {
                        let at = offset + found;
                        first.get_or_insert(at);
                        matches += 1;
                        offset = at + query.len().max(1);
                    }
                    if first_snippet.is_none() {
                        first_snippet = first.map(|at| snippet(original, at, query.len()));
                    }
                };
                if doc.committed.could_contain_ascii(query) {
                    let committed = doc.committed.materialize();
                    scan(&committed);
                }
                if doc.pending.could_contain_ascii(query) {
                    scan(&doc.pending.original);
                }
                (title_match, first_snippet, matches)
            }
            Self::Unicode(query) => {
                let title_match = doc.title.to_lowercase().contains(query.as_str());
                let mut matches = 0;
                let mut first_snippet = None;
                let mut scan = |original: &str| {
                    let lowered = original.to_lowercase();
                    matches += lowered.matches(query.as_str()).count();
                    if first_snippet.is_none() {
                        first_snippet = lowered
                            .find(query.as_str())
                            .map(|at| snippet(&lowered, at, query.len()));
                    }
                };
                let committed = doc.committed.materialize();
                scan(&committed);
                scan(&doc.pending.original);
                (title_match, first_snippet, matches)
            }
        };
        (title_match || snippet.is_some()).then(|| SearchHit {
            session: doc.session,
            title: doc.title.clone(),
            updated_at: doc.updated_at,
            title_match,
            snippet,
            matches,
        })
    }
}

fn snippet(text: &str, at: usize, len: usize) -> String {
    let line_start = memchr::memrchr(b'\n', &text.as_bytes()[..at]).map_or(0, |index| index + 1);
    let line_end = memchr::memchr(b'\n', &text.as_bytes()[at + len..])
        .map_or(text.len(), |index| at + len + index);
    let mut start = at.saturating_sub(SNIPPET_CONTEXT).max(line_start);
    while !text.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (at + len + SNIPPET_CONTEXT).min(line_end);
    while !text.is_char_boundary(end) {
        end += 1;
    }
    let body: String = text[start..end]
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect();
    let body = body.trim();
    match (start > line_start, end < line_end) {
        (true, true) => format!("…{body}…"),
        (true, false) => format!("…{body}"),
        (false, true) => format!("{body}…"),
        (false, false) => body.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::AccountRef;
    use hl_core::AccountSlot;
    use std::io::Write;
    use std::path::PathBuf;

    fn codex_line(role: &str, text: &str) -> String {
        let kind = if role == "user" {
            "input_text"
        } else {
            "output_text"
        };
        format!(
            "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"{role}\",\"content\":[{{\"type\":\"{kind}\",\"text\":\"{text}\"}}]}}}}\n"
        )
    }

    fn claude_line(text: &str) -> String {
        format!(
            "{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"{text}\"}},{{\"type\":\"tool_use\",\"id\":\"t\",\"name\":\"Bash\",\"input\":{{\"command\":\"cargo build\"}}}}]}}}}\n"
        )
    }

    fn found(source: Source, native: &str, title: &str) -> Found {
        let (slot, updated_at) = match &source {
            Source::Codex(path) => (
                AccountSlot::CodexMain,
                FileFingerprint::at(path).unwrap().time(),
            ),
            Source::Claude(path) => (
                AccountSlot::ClaudeMain,
                FileFingerprint::at(path).unwrap().time(),
            ),
            Source::Devin { .. } => (
                AccountSlot::DevinMain,
                DateTime::from_timestamp(1_800_000_000, 0).unwrap(),
            ),
        };
        Found {
            account: AccountRef::from_slot(slot),
            native_id: native.into(),
            title: title.into(),
            cwd: PathBuf::from("/code"),
            updated_at,
            source,
        }
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        paths: Vec<PathBuf>,
        found: Vec<Found>,
    }

    fn fixture(count: usize) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let mut paths = Vec::new();
        let mut found_list = Vec::new();
        for index in 0..count {
            let codex = dir.path().join(format!("rollout-{index}.jsonl"));
            let mut text = String::from("{\"type\":\"session_meta\",\"payload\":{\"id\":\"x\"}}\n");
            text.push_str(&codex_line("user", &format!("Fix the retry loop {index}")));
            text.push_str(&codex_line(
                "assistant",
                &format!("Looked at Parser {index}"),
            ));
            std::fs::write(&codex, text).unwrap();
            found_list.push(found(
                Source::Codex(codex.clone()),
                &format!("codex-{index}"),
                &format!("Codex chat {index}"),
            ));
            paths.push(codex);
            let claude = dir.path().join(format!("claude-{index}.jsonl"));
            std::fs::write(&claude, claude_line(&format!("Claude answer {index}"))).unwrap();
            found_list.push(found(
                Source::Claude(claude.clone()),
                &format!("claude-{index}"),
                &format!("Claude chat {index}"),
            ));
            paths.push(claude);
        }
        Fixture {
            _dir: dir,
            paths,
            found: found_list,
        }
    }

    fn refound(found: &[Found]) -> Vec<Found> {
        found
            .iter()
            .map(|item| match &item.source {
                Source::Codex(path) | Source::Claude(path) => Found {
                    updated_at: FileFingerprint::at(path).map_or(item.updated_at, |f| f.time()),
                    ..item.clone()
                },
                Source::Devin { .. } => item.clone(),
            })
            .collect()
    }

    fn assert_matches_uncached(index: &mut SearchIndex, found: &[Found], queries: &[&str]) {
        for query in queries {
            assert_eq!(
                index.search(query, 1000),
                search_uncached(found, query, 1000),
                "query {query:?}"
            );
        }
    }

    fn append_to(path: &Path, text: &str) {
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(text.as_bytes()).unwrap();
    }

    #[test]
    fn compressed_text_roundtrips_and_indexes_append_boundaries() {
        let mut first = Text::default();
        first.push("alpha end");
        let mut second = Text::default();
        second.push("start omega");
        let mut compressed = CompressedText::from_text(first);
        compressed.extend_text(second);
        assert_eq!(compressed.blocks.len(), 2);
        assert_eq!(compressed.materialize(), "alpha end\nstart omega\n");
        assert!(compressed.could_contain_ascii("d\nst"));
        assert!(!compressed.could_contain_ascii("d\nsx"));
    }

    #[test]
    fn indexes_titles_and_transcript_content() {
        let fixture = fixture(3);
        let mut index = SearchIndex::new();
        let stats = index.refresh(&fixture.found);
        assert_eq!(stats.rebuilt, 6);
        let hits = index.search("RETRY loop 1", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "Codex chat 1");
        assert!(!hits[0].title_match);
        assert_eq!(hits[0].snippet.as_deref(), Some("Fix the retry loop 1"));
        let hits = index.search("claude chat", 10);
        assert_eq!(hits.len(), 3);
        assert!(hits.iter().all(|hit| hit.title_match));
        assert_eq!(index.search("bash  cargo build", 10).len(), 3);
        assert!(index.search("nothing like this", 10).is_empty());
    }

    #[test]
    fn a_saved_index_roundtrips_without_rereading_transcripts() {
        let fixture = fixture(3);
        let mut index = SearchIndex::new();
        index.refresh(&fixture.found);
        let path = fixture._dir.path().join("search-index.bin");
        index.save_cached(&path);
        let mut loaded = SearchIndex::load_cached(path.as_path()).unwrap();
        let stats = loaded.refresh(&fixture.found);
        assert_eq!(stats.unchanged, 6);
        assert_eq!(stats.bytes_read, 0);
        assert_eq!(
            loaded.search("retry loop 1", 10),
            index.search("retry loop 1", 10)
        );
    }

    #[test]
    fn unchanged_files_are_not_read_again() {
        let fixture = fixture(4);
        let mut index = SearchIndex::new();
        index.refresh(&fixture.found);
        let stats = index.refresh(&fixture.found);
        assert_eq!(stats.unchanged, 8);
        assert_eq!(stats.bytes_read, 0);
        assert_matches_uncached(&mut index, &fixture.found, &["retry", "answer 2", "chat"]);
    }

    #[test]
    fn appended_content_matches_an_uncached_scan() {
        let fixture = fixture(4);
        let mut index = SearchIndex::new();
        index.refresh(&fixture.found);
        assert!(index.search("brand new needle", 10).is_empty());
        append_to(&fixture.paths[2], &codex_line("user", "brand new needle"));
        append_to(&fixture.paths[3], &claude_line("Another brand new needle"));
        let found = refound(&fixture.found);
        let stats = index.refresh(&found);
        assert_eq!(stats.appended, 2);
        assert_eq!(stats.rebuilt, 0);
        assert_eq!(stats.unchanged, 6);
        assert_eq!(index.search("brand new needle", 10).len(), 2);
        assert_matches_uncached(
            &mut index,
            &found,
            &["brand new needle", "retry", "answer", "chat 1", "cargo"],
        );
    }

    #[test]
    fn a_partial_trailing_line_is_indexed_and_completed_later() {
        let fixture = fixture(1);
        let path = &fixture.paths[0];
        let line = codex_line("assistant", "streamed half then whole");
        let (first, second) = line.split_at(40);
        let mut index = SearchIndex::new();
        index.refresh(&fixture.found);
        append_to(path, first);
        let found = refound(&fixture.found);
        index.refresh(&found);
        assert!(index.search("streamed half", 10).is_empty());
        assert_matches_uncached(&mut index, &found, &["streamed half", "retry"]);
        append_to(path, second.trim_end_matches('\n'));
        let found = refound(&fixture.found);
        let stats = index.refresh(&found);
        assert_eq!(stats.appended, 1);
        assert_eq!(index.search("streamed half", 10).len(), 1);
        assert_matches_uncached(&mut index, &found, &["streamed half", "retry"]);
        append_to(
            path,
            &format!("\n{}", codex_line("user", "after the newline")),
        );
        let found = refound(&fixture.found);
        index.refresh(&found);
        assert_eq!(index.search("after the newline", 10).len(), 1);
        assert_matches_uncached(&mut index, &found, &["streamed half", "after the newline"]);
    }

    #[test]
    fn rewritten_and_truncated_files_are_rebuilt() {
        let fixture = fixture(3);
        let mut index = SearchIndex::new();
        index.refresh(&fixture.found);
        let mut longer = codex_line("user", "Rewritten from scratch");
        longer.push_str(&"x".repeat(64));
        longer.push('\n');
        longer.push_str(&codex_line("assistant", "padding padding padding padding"));
        std::fs::write(&fixture.paths[0], &longer).unwrap();
        std::fs::write(&fixture.paths[1], claude_line("short")).unwrap();
        let found = refound(&fixture.found);
        let stats = index.refresh(&found);
        assert_eq!(stats.rebuilt, 2);
        assert!(index.search("retry loop 0", 10).is_empty());
        assert!(index.search("claude answer 0", 10).is_empty());
        assert_eq!(index.search("rewritten from scratch", 10).len(), 1);
        assert_matches_uncached(
            &mut index,
            &found,
            &["rewritten", "short", "retry", "answer"],
        );
    }

    #[test]
    fn a_large_file_rewritten_beyond_its_boundary_window_is_rebuilt() {
        let fixture = fixture(1);
        let path = &fixture.paths[0];
        let mut text = String::new();
        for line in 0..200 {
            text.push_str(&codex_line("assistant", &format!("filler line {line:04}")));
        }
        std::fs::write(path, &text).unwrap();
        let mut index = SearchIndex::new();
        index.refresh(&refound(&fixture.found));
        let rewritten = text.replacen("filler line 0199", "swapped line 0199", 1);
        let mut rewritten = rewritten.replacen("filler line 0000", "swapped line 0000", 1);
        rewritten.push_str(&codex_line("user", "and appended"));
        std::fs::write(path, &rewritten).unwrap();
        let found = refound(&fixture.found);
        let stats = index.refresh(&found);
        assert_eq!(stats.rebuilt, 1);
        assert_matches_uncached(
            &mut index,
            &found,
            &["swapped line", "filler line 0199", "appended"],
        );
    }

    #[test]
    fn deleted_sessions_leave_the_index() {
        let fixture = fixture(3);
        let mut index = SearchIndex::new();
        index.refresh(&fixture.found);
        std::fs::remove_file(&fixture.paths[0]).unwrap();
        let found: Vec<Found> = fixture.found[1..].to_vec();
        let stats = index.refresh(&found);
        assert_eq!(stats.removed, 1);
        assert_eq!(index.len(), 5);
        assert!(index.search("retry loop 0", 10).is_empty());
        assert_matches_uncached(&mut index, &found, &["retry", "chat"]);
    }

    #[test]
    fn devin_sessions_reload_only_when_their_activity_changes() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sessions.db");
        let connection = rusqlite::Connection::open(&db).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, working_directory TEXT NOT NULL, \
                 title TEXT, last_activity_at INTEGER NOT NULL, main_chain_id INTEGER, hidden INTEGER NOT NULL DEFAULT 0);
                 CREATE TABLE message_nodes (session_id TEXT, node_id INTEGER, parent_node_id INTEGER, chat_message TEXT);
                 INSERT INTO sessions VALUES ('fox', '/code', 'Plan', 1800000000, 1, 0);
                 INSERT INTO message_nodes VALUES ('fox', 0, NULL, '{\"role\":\"user\",\"content\":\"plan the cache\"}');
                 INSERT INTO message_nodes VALUES ('fox', 1, 0, '{\"role\":\"assistant\",\"content\":\"First draft\"}');",
            )
            .unwrap();
        let source = Source::Devin {
            db: db.clone(),
            id: "fox".into(),
        };
        let first = vec![found(source, "fox", "Plan")];
        let mut index = SearchIndex::new();
        index.refresh(&first);
        assert_eq!(index.search("first draft", 10).len(), 1);
        connection
            .execute_batch(
                "INSERT INTO message_nodes VALUES ('fox', 2, 1, '{\"role\":\"assistant\",\"content\":\"Second draft\"}');
                 UPDATE sessions SET main_chain_id = 2, last_activity_at = 1800000100;",
            )
            .unwrap();
        assert_eq!(index.refresh(&first).unchanged, 1);
        let second = vec![Found {
            updated_at: DateTime::from_timestamp(1_800_000_100, 0).unwrap(),
            ..first[0].clone()
        }];
        assert_eq!(index.refresh(&second).rebuilt, 1);
        assert_eq!(index.search("second draft", 10).len(), 1);
        assert_matches_uncached(&mut index, &second, &["draft", "plan"]);
    }

    #[test]
    fn unicode_queries_fold_case_and_ranking_puts_titles_first() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.jsonl");
        let b = dir.path().join("b.jsonl");
        std::fs::write(&a, codex_line("user", "Überprüfe den Café")).unwrap();
        std::fs::write(&b, codex_line("user", "nothing")).unwrap();
        let list = vec![
            found(Source::Codex(a), "a", "Notes"),
            found(Source::Codex(b), "b", "ÜBERPRÜFE café title"),
        ];
        let mut index = SearchIndex::new();
        index.refresh(&list);
        let hits = index.search("überprüfe", 10);
        assert_eq!(hits.len(), 2);
        assert!(hits[0].title_match);
        assert_eq!(hits[0].title, "ÜBERPRÜFE café title");
        assert_eq!(hits[1].snippet.as_deref(), Some("überprüfe den café"));
        assert_eq!(index.search("CAFÉ", 1).len(), 1);
    }
}

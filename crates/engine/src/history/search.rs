use super::{FileFingerprint, Found, MAX_HISTORY_LINE_BYTES, Source, claude, codex, cursor, devin};
use chrono::{DateTime, Utc};
use hl_core::{
    AgentEvent, HistorySearchHit, SessionId, ToolContent, fold_search_text,
    original_span_for_folded_match,
};
use memchr::memmem::Finder;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use xxhash_rust::xxh3::Xxh3;

static CODEX_MARKER: LazyLock<Finder<'static>> =
    LazyLock::new(|| Finder::new(b"\"response_item\""));
static CLAUDE_USER_MARKER: LazyLock<Finder<'static>> = LazyLock::new(|| Finder::new(b"\"user\""));
static CLAUDE_ASSISTANT_MARKER: LazyLock<Finder<'static>> =
    LazyLock::new(|| Finder::new(b"\"assistant\""));

const PARALLEL_SEARCH_BYTES: usize = 1024 * 1024;
const SNIPPET_CONTEXT: usize = 48;

pub type SearchHit = HistorySearchHit;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RefreshStats {
    pub unchanged: usize,
    pub appended: usize,
    pub rebuilt: usize,
    pub removed: usize,
    pub bytes_read: u64,
}

pub struct SearchIndex {
    docs: HashMap<SessionId, Doc>,
    byte_presence: u128,
    word_pairs: [u64; WORD_ALPHABET],
    metadata: bool,
    metadata_dirty: bool,
}

impl Default for SearchIndex {
    fn default() -> Self {
        Self {
            docs: HashMap::new(),
            byte_presence: 0,
            word_pairs: [0; WORD_ALPHABET],
            metadata: true,
            metadata_dirty: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Revision {
    File {
        fingerprint: FileFingerprint,
        offset: u64,
        prefix_hash: u128,
    },
    Activity(DateTime<Utc>),
    Missing,
}

const WORD_ALPHABET: usize = 37;
const WORD_SENTINEL: u8 = WORD_ALPHABET as u8;

const fn ascii_byte_bits() -> [u128; 256] {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < 128 {
        table[byte] = 1_u128 << byte;
        byte += 1;
    }
    table
}

static ASCII_BYTE_BITS: [u128; 256] = ascii_byte_bits();
static WORD_INDEXES: [u8; 256] = word_indexes();

#[derive(Clone, Debug, PartialEq, Eq)]
struct TextMetadata {
    // ASCII byte and ordered word-character-pair presence let case-insensitive
    // searches skip transcripts that cannot contain a query.
    byte_presence: u128,
    word_pairs: [u64; WORD_ALPHABET],
    first_word_index: Option<u8>,
    last_word_index: Option<u8>,
}

impl Default for TextMetadata {
    fn default() -> Self {
        Self {
            byte_presence: 0,
            word_pairs: [0; WORD_ALPHABET],
            first_word_index: None,
            last_word_index: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Text {
    original: String,
    folded: String,
    metadata: Option<Box<TextMetadata>>,
}

impl Text {
    // `folded` stays empty until the first non-ASCII push materializes it.
    fn ascii(&self) -> bool {
        self.folded.is_empty()
    }

    fn materialize_folded(&mut self) {
        if self.ascii() {
            self.folded = fold_search_text(&self.original);
        }
    }

    fn push(&mut self, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let text_ascii = text.is_ascii();
        let was_ascii = self.ascii();
        if was_ascii && !text_ascii {
            self.materialize_folded();
        }
        let folded = (!was_ascii || !text_ascii).then(|| fold_search_text(text));
        if self.metadata.is_some() {
            self.scan_metadata(folded.as_deref().unwrap_or(text));
            self.mark_byte(b'\n');
        }
        if let Some(folded) = folded {
            self.folded.push_str(&folded);
            self.folded.push('\n');
        }
        self.original.push_str(text);
        self.original.push('\n');
    }

    fn ensure_metadata(&mut self) {
        if self.metadata.is_some() {
            return;
        }
        let text = if self.ascii() {
            &self.original
        } else {
            &self.folded
        };
        let mut metadata = TextMetadata::default();
        scan_metadata_into(
            text,
            &mut metadata.byte_presence,
            &mut metadata.word_pairs,
            &mut metadata.first_word_index,
            &mut metadata.last_word_index,
        );
        self.metadata = Some(Box::new(metadata));
    }

    fn clear_metadata(&mut self) {
        self.metadata = None;
    }

    fn scan_metadata(&mut self, text: &str) {
        if let Some(metadata) = &mut self.metadata {
            scan_metadata_into(
                text,
                &mut metadata.byte_presence,
                &mut metadata.word_pairs,
                &mut metadata.first_word_index,
                &mut metadata.last_word_index,
            );
        }
    }

    fn extend(&mut self, mut other: Text) {
        if self.original.is_empty() {
            *self = other;
        } else {
            if self.metadata.is_some() && other.metadata.is_none() {
                other.ensure_metadata();
            }
            let merge_metadata = self.metadata.is_some() && other.metadata.is_some();
            if !other.ascii() {
                self.materialize_folded();
            }
            self.original.push_str(&other.original);
            if merge_metadata {
                let other_metadata = other.metadata.as_ref().unwrap();
                let boundary = (
                    self.metadata
                        .as_ref()
                        .and_then(|metadata| metadata.last_word_index),
                    other_metadata.first_word_index,
                );
                let first = self
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.first_word_index);
                let last = self
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.last_word_index);
                self.merge_byte_presence(&other);
                if let (Some(last), Some(first)) = boundary
                    && let Some(metadata) = &mut self.metadata
                {
                    mark_word_pair_indexes(&mut metadata.word_pairs, last, first);
                }
                if let Some(metadata) = &mut self.metadata {
                    metadata.first_word_index = first.or(other_metadata.first_word_index);
                    metadata.last_word_index = other_metadata.last_word_index.or(last);
                }
            } else {
                self.clear_metadata();
            }
            if self.ascii() {
                debug_assert!(other.ascii());
            } else if other.ascii() {
                let start = self.folded.len();
                self.folded.push_str(&other.original);
                self.folded[start..].make_ascii_lowercase();
            } else {
                self.folded.push_str(&other.folded);
            }
        }
    }

    fn mark_byte(&mut self, byte: u8) {
        if let Some(metadata) = &mut self.metadata {
            mark_ascii_byte(&mut metadata.byte_presence, byte);
        }
    }

    fn merge_byte_presence(&mut self, other: &Text) {
        if let (Some(metadata), Some(other_metadata)) = (&mut self.metadata, &other.metadata) {
            metadata.byte_presence |= other_metadata.byte_presence;
            for (pairs, addition) in metadata
                .word_pairs
                .iter_mut()
                .zip(&other_metadata.word_pairs)
            {
                *pairs |= addition;
            }
        }
    }

    fn len(&self) -> usize {
        self.original.len()
    }

    fn compact(&mut self) {
        self.original.shrink_to_fit();
        self.folded.shrink_to_fit();
    }
}

#[derive(Debug)]
struct Doc {
    session: SessionId,
    source: Source,
    title: String,
    title_folded: String,
    updated_at: DateTime<Utc>,
    revision: Revision,
    committed: Text,
    pending: Text,
}

enum Update {
    Keep,
    Retitle,
    Append(Doc),
    Replace(Doc),
}

enum Plan<'a> {
    Keep,
    Append(&'a Doc, FileFingerprint),
    Rebuild,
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
        let updates: Vec<(Update, RefreshStats)> = unique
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
                            Update::Retitle
                        } else {
                            Update::Keep
                        }
                    }
                    Plan::Append(doc, fingerprint) => {
                        match append(doc, found, fingerprint, &mut stats) {
                            Some(doc) => {
                                stats.appended = 1;
                                Update::Append(doc)
                            }
                            None => {
                                stats.rebuilt = 1;
                                Update::Replace(build(found, &mut stats))
                            }
                        }
                    }
                    Plan::Rebuild => {
                        stats.rebuilt = 1;
                        Update::Replace(build(found, &mut stats))
                    }
                };
                (doc, stats)
            })
            .collect();
        let mut metadata_changed = stats.removed > 0;
        for (found, (update, delta)) in unique.into_iter().zip(updates) {
            stats.unchanged += delta.unchanged;
            stats.appended += delta.appended;
            stats.rebuilt += delta.rebuilt;
            stats.bytes_read += delta.bytes_read;
            match update {
                Update::Keep => {}
                Update::Retitle => {
                    metadata_changed = true;
                    let doc = self.docs.get_mut(&found.session_id()).unwrap();
                    doc.title_folded = fold_search_text(&found.title);
                    doc.title.clone_from(&found.title);
                    doc.updated_at = found.updated_at;
                }
                Update::Append(mut delta) => {
                    metadata_changed = true;
                    let doc = self.docs.get_mut(&delta.session).unwrap();
                    doc.committed.extend(delta.committed);
                    delta.committed = std::mem::take(&mut doc.committed);
                    *doc = delta;
                }
                Update::Replace(doc) => {
                    metadata_changed = true;
                    self.docs.insert(doc.session, doc);
                }
            }
        }
        if metadata_changed {
            self.metadata_dirty = true;
        }
        stats
    }

    fn ensure_metadata(&mut self) {
        if !self.metadata || !self.metadata_dirty {
            return;
        }
        self.docs.par_iter_mut().for_each(|(_, doc)| {
            doc.committed.ensure_metadata();
            doc.pending.ensure_metadata();
        });
        self.rebuild_byte_presence();
        self.metadata_dirty = false;
    }

    fn rebuild_byte_presence(&mut self) {
        self.byte_presence = 0;
        self.word_pairs = [0; WORD_ALPHABET];
        for doc in self.docs.values() {
            merge_text_presence(
                &mut self.byte_presence,
                &mut self.word_pairs,
                &doc.committed,
            );
            merge_text_presence(&mut self.byte_presence, &mut self.word_pairs, &doc.pending);
            mark_ascii_bytes(&mut self.byte_presence, doc.title_folded.as_bytes());
            scan_word_pairs(doc.title_folded.as_bytes(), &mut self.word_pairs);
        }
    }

    pub fn search(&mut self, query: &str, limit: usize) -> Vec<SearchHit> {
        let query = query.trim();
        if query.is_empty() || limit == 0 {
            return Vec::new();
        }
        let requirements = parse_requirements(query);
        if self.metadata {
            self.ensure_metadata();
            if requirements_impossible(&requirements, self.byte_presence, &self.word_pairs) {
                return Vec::new();
            }
        }
        let matcher = Matcher::compile(query, requirements);
        let total: usize = self
            .docs
            .values()
            .map(|doc| doc.committed.len() + doc.pending.len())
            .sum();
        let mut hits: Vec<SearchHit> = if total >= PARALLEL_SEARCH_BYTES {
            self.docs
                .par_iter()
                .filter_map(|(_, doc)| matcher.hit(doc))
                .collect()
        } else {
            self.docs
                .values()
                .filter_map(|doc| matcher.hit(doc))
                .collect()
        };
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

impl SearchIndex {
    fn without_metadata() -> Self {
        Self {
            metadata: false,
            metadata_dirty: false,
            ..Self::default()
        }
    }
}

pub fn search_uncached(found: &[Found], query: &str, limit: usize) -> Vec<SearchHit> {
    let mut index = SearchIndex::without_metadata();
    index.refresh(found);
    index.search(query, limit)
}

fn plan<'a>(existing: Option<&'a Doc>, found: &Found) -> Plan<'a> {
    let Some(doc) = existing.filter(|doc| doc.source == found.source) else {
        return Plan::Rebuild;
    };
    match (&found.source, &doc.revision) {
        (Source::Devin { .. } | Source::Cursor { .. }, Revision::Activity(at))
            if *at == found.updated_at =>
        {
            Plan::Keep
        }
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
        title_folded: fold_search_text(&found.title),
        updated_at: found.updated_at,
        revision,
        committed: Text::default(),
        pending: Text::default(),
    }
}

fn build(found: &Found, stats: &mut RefreshStats) -> Doc {
    match &found.source {
        Source::Devin { db, id } => {
            let mut doc = empty_doc(found, Revision::Activity(found.updated_at));
            if let Ok(builder) = devin::load(db, id) {
                push_events(&mut doc.committed, &builder.events);
            }
            doc.committed.compact();
            doc.pending.compact();
            doc
        }
        Source::Cursor { db, id } => {
            let mut doc = empty_doc(found, Revision::Activity(found.updated_at));
            if let Ok(builder) = cursor::load(db, id) {
                push_events(&mut doc.committed, &builder.events);
            }
            doc.committed.compact();
            doc.pending.compact();
            doc
        }
        Source::Codex(path) | Source::Claude(path) => {
            let Some(fingerprint) = FileFingerprint::at(path) else {
                return empty_doc(found, Revision::Missing);
            };
            let Some(mut doc) = read_history(path, found, fingerprint, None, stats) else {
                return empty_doc(found, Revision::Missing);
            };
            doc.committed.compact();
            doc.pending.compact();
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
        prefix_hash,
        ..
    } = doc.revision
    else {
        return None;
    };
    read_history(path, found, fingerprint, Some((offset, prefix_hash)), stats)
}

// Validate the entire old prefix (including middle-only rewrites), then
// continue the same digest and parse only new records from this file handle.
fn read_history(
    path: &std::path::Path,
    found: &Found,
    fingerprint: FileFingerprint,
    prefix: Option<(u64, u128)>,
    stats: &mut RefreshStats,
) -> Option<Doc> {
    let file = std::fs::File::open(path).ok()?;
    let mut buffer = vec![0; 64 * 1024];
    let mut digest = Xxh3::new();
    let mut position = 0;
    if let Some((offset, expected)) = prefix {
        if offset > fingerprint.len {
            return None;
        }
        while position < offset {
            let count = (offset - position).min(buffer.len() as u64) as usize;
            super::read_exact_at_into(&file, position, &mut buffer[..count]).ok()?;
            digest.update(&buffer[..count]);
            position += count as u64;
            stats.bytes_read += count as u64;
        }
        if digest.digest128() != expected {
            return None;
        }
    }
    let mut doc = empty_doc(found, Revision::Missing);
    let mut line_buffer = Vec::new();
    let mut offset = position;
    let mut committed_digest = digest.clone();
    let mut line_start = position;
    while position < fingerprint.len {
        let count = (fingerprint.len - position).min(buffer.len() as u64) as usize;
        let chunk = &mut buffer[..count];
        super::read_exact_at_into(&file, position, chunk).ok()?;
        stats.bytes_read += count as u64;
        let chunk_start = position;
        let mut start = 0;
        for end in memchr::memchr_iter(b'\n', chunk) {
            let part = &chunk[start..end];
            let line_end = chunk_start + end as u64;
            if line_start >= chunk_start {
                index_line(&found.source, part, &mut doc.committed);
            } else {
                let len = usize::try_from(line_end - line_start).ok()?;
                if len <= MAX_HISTORY_LINE_BYTES {
                    super::read_line_at(&file, line_start, len, &mut line_buffer).ok()?;
                    stats.bytes_read += len as u64;
                    index_line(&found.source, &line_buffer[..len], &mut doc.committed);
                }
            }
            line_start = line_end + 1;
            start = end + 1;
        }
        // Only newline-terminated records survive the next refresh.
        if start > 0 {
            digest.update(&chunk[..start]);
            committed_digest = digest.clone();
            offset = position + start as u64;
        }
        digest.update(&chunk[start..]);
        position += count as u64;
    }
    let pending_len = fingerprint.len.saturating_sub(line_start);
    if pending_len > 0 && pending_len <= MAX_HISTORY_LINE_BYTES as u64 {
        let len = usize::try_from(pending_len).ok()?;
        super::read_line_at(&file, line_start, len, &mut line_buffer).ok()?;
        stats.bytes_read += len as u64;
        index_line(&found.source, &line_buffer[..len], &mut doc.pending);
    }
    doc.revision = Revision::File {
        fingerprint,
        offset,
        prefix_hash: committed_digest.digest128(),
    };
    Some(doc)
}

fn index_line(source: &Source, line: &[u8], out: &mut Text) {
    if line.is_empty() || line.len() > MAX_HISTORY_LINE_BYTES {
        return;
    }
    let builder = match source {
        Source::Codex(_) => {
            if CODEX_MARKER.find(line).is_none() {
                return;
            }
            let Ok(entry): Result<codex::Record, _> = sonic_rs::from_slice(line) else {
                return;
            };
            codex::build(std::iter::once(entry))
        }
        Source::Claude(_) => {
            if CLAUDE_USER_MARKER.find(line).is_none()
                && CLAUDE_ASSISTANT_MARKER.find(line).is_none()
            {
                return;
            }
            let Ok(entry): Result<claude::Record, _> = sonic_rs::from_slice(line) else {
                return;
            };
            claude::build(std::iter::once(entry))
        }
        Source::Devin { .. } | Source::Cursor { .. } => return,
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

#[derive(Clone, Debug, PartialEq, Eq)]
enum Requirement {
    Term(String),
    Phrase(Vec<String>),
}

#[derive(Clone, Copy)]
struct AsciiNeedle {
    pivot: usize,
    lower: u8,
    upper: u8,
    alphabetic: bool,
}

impl AsciiNeedle {
    fn new(needle: &str) -> Self {
        let bytes = needle.as_bytes();
        let pivot = bytes
            .iter()
            .enumerate()
            .max_by_key(|(index, byte)| (ascii_frequency_class(**byte), *index))
            .map(|(index, _)| index)
            .unwrap_or(0);
        let pivot_byte = bytes.get(pivot).copied().unwrap_or(0);
        Self {
            pivot,
            lower: pivot_byte.to_ascii_lowercase(),
            upper: pivot_byte.to_ascii_uppercase(),
            alphabetic: bytes.iter().any(u8::is_ascii_alphabetic),
        }
    }
}

enum CompiledRequirement {
    Term {
        term: String,
        finder: Finder<'static>,
        len: usize,
        ascii: AsciiNeedle,
    },
    Phrase {
        first: String,
        first_finder: Finder<'static>,
        first_len: usize,
        first_ascii: AsciiNeedle,
        rest: Vec<String>,
    },
}

struct Matcher {
    requirements: Vec<CompiledRequirement>,
    exact_unquoted: Option<(String, Finder<'static>, usize, AsciiNeedle)>,
}

fn snippet_at(indexed: &Text, at: usize, end: usize) -> String {
    let (start, stop) = if indexed.ascii() {
        (at, end)
    } else {
        original_span_for_folded_match(&indexed.original, at, end).unwrap_or((at, end))
    };
    make_snippet(&indexed.original, start, stop.saturating_sub(start))
}

impl Matcher {
    fn compile(query: &str, parsed: Vec<Requirement>) -> Self {
        let exact_unquoted = (parsed.len() > 1
            && parsed
                .iter()
                .all(|requirement| matches!(requirement, Requirement::Term(_))))
        .then(|| {
            let folded = fold_search_text(query.trim());
            let len = folded.len();
            (
                folded.clone(),
                Finder::new(folded.as_bytes()).into_owned(),
                len,
                AsciiNeedle::new(&folded),
            )
        });
        let requirements = parsed
            .into_iter()
            .filter_map(|req| match req {
                Requirement::Term(term) => {
                    let len = term.len();
                    Some(CompiledRequirement::Term {
                        finder: Finder::new(term.as_bytes()).into_owned(),
                        ascii: AsciiNeedle::new(&term),
                        term,
                        len,
                    })
                }
                Requirement::Phrase(mut words) => {
                    if words.is_empty() {
                        return None;
                    }
                    let first = words.remove(0);
                    let first_len = first.len();
                    Some(CompiledRequirement::Phrase {
                        first_finder: Finder::new(first.as_bytes()).into_owned(),
                        first_ascii: AsciiNeedle::new(&first),
                        first,
                        first_len,
                        rest: words,
                    })
                }
            })
            .collect();
        Self {
            requirements,
            exact_unquoted,
        }
    }

    fn hit(&self, doc: &Doc) -> Option<SearchHit> {
        let mut title_match = true;
        // Delay Unicode offset conversion and formatting until every term matched.
        let mut candidate = None;
        for requirement in &self.requirements {
            let title_hit = find_requirement(&doc.title_folded, requirement).is_some();
            title_match &= title_hit;
            if let Some((at, end)) = find_text_requirement(&doc.committed, requirement) {
                candidate.get_or_insert((&doc.committed, at, end));
            } else if let Some((at, end)) = find_text_requirement(&doc.pending, requirement) {
                candidate.get_or_insert((&doc.pending, at, end));
            } else if !title_hit {
                return None;
            }
        }
        if let Some((needle, finder, len, ascii)) = &self.exact_unquoted {
            for text in [&doc.committed, &doc.pending] {
                let at = if text.ascii() {
                    find_ascii_case_insensitive(
                        &text.original,
                        needle,
                        finder,
                        *ascii,
                        text.metadata
                            .as_ref()
                            .map(|metadata| metadata.byte_presence),
                    )
                } else {
                    finder.find(text.folded.as_bytes())
                };
                if let Some(at) = at {
                    candidate = Some((text, at, at + *len));
                    break;
                }
            }
        }
        let snippet = candidate.map(|(text, at, end)| snippet_at(text, at, end));
        (title_match || snippet.is_some()).then(|| SearchHit {
            session: doc.session,
            title: doc.title.clone(),
            updated_at: doc.updated_at,
            title_match,
            snippet,
        })
    }
}

fn scan_metadata_into(
    text: &str,
    byte_presence: &mut u128,
    word_pairs: &mut [u64; WORD_ALPHABET],
    first_word_index: &mut Option<u8>,
    last_word_index: &mut Option<u8>,
) {
    let mut previous_token_end = *last_word_index;
    let mut first = *first_word_index;
    let mut last = *last_word_index;
    let mut previous = WORD_SENTINEL;
    for byte in text.bytes() {
        *byte_presence |= ASCII_BYTE_BITS[byte as usize];
        let index = WORD_INDEXES[byte as usize];
        if index != WORD_SENTINEL {
            if previous != WORD_SENTINEL {
                mark_word_pair_indexes(word_pairs, previous, index);
            } else {
                if first.is_none() {
                    first = Some(index);
                }
                if let Some(previous_end) = previous_token_end {
                    mark_word_pair_indexes(word_pairs, previous_end, index);
                }
            }
        } else if previous != WORD_SENTINEL {
            previous_token_end = Some(previous);
            last = Some(previous);
        }
        previous = index;
    }
    if previous != WORD_SENTINEL {
        last = Some(previous);
    }
    *first_word_index = first;
    *last_word_index = last;
}

fn mark_ascii_byte(presence: &mut u128, byte: u8) {
    debug_assert!(byte.is_ascii());
    *presence |= 1_u128 << byte;
}

fn mark_ascii_bytes(presence: &mut u128, bytes: &[u8]) {
    for byte in bytes {
        if byte.is_ascii() {
            mark_ascii_byte(presence, *byte);
        }
    }
}

fn merge_text_presence(presence: &mut u128, word_pairs: &mut [u64; WORD_ALPHABET], text: &Text) {
    if let Some(metadata) = &text.metadata {
        *presence |= metadata.byte_presence;
        for (merged, present) in word_pairs.iter_mut().zip(&metadata.word_pairs) {
            *merged |= present;
        }
    }
}

fn requirements_impossible(
    requirements: &[Requirement],
    presence: u128,
    word_pairs: &[u64; WORD_ALPHABET],
) -> bool {
    requirements.iter().any(|requirement| match requirement {
        Requirement::Term(term) => {
            !ascii_needle_present(presence, term.as_bytes())
                || !ascii_term_pairs_present(word_pairs, term.as_bytes())
        }
        Requirement::Phrase(words) => {
            words
                .iter()
                .any(|word| !ascii_needle_present(presence, word.as_bytes()))
                || !ascii_phrase_pairs_present(word_pairs, words)
        }
    })
}

fn parse_requirements(query: &str) -> Vec<Requirement> {
    let mut requirements = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let chars = query.trim().chars();
    for char in chars {
        if let Some(closing) = quote {
            if char == closing {
                finish_phrase(&mut current, &mut requirements);
                quote = None;
            } else {
                current.push(char);
            }
            continue;
        }
        match char {
            '"' | '“' if current.is_empty() => {
                quote = Some(if char == '“' { '”' } else { '"' });
            }
            char if char.is_whitespace() => push_term(&mut current, &mut requirements),
            _ => current.push(char),
        }
    }
    if quote.is_some() {
        finish_phrase(&mut current, &mut requirements);
    } else {
        push_term(&mut current, &mut requirements);
    }
    requirements
}

fn push_term(current: &mut String, requirements: &mut Vec<Requirement>) {
    let term = fold_search_text(current.trim());
    if !term.is_empty() {
        requirements.push(Requirement::Term(term));
    }
    current.clear();
}

fn finish_phrase(current: &mut String, requirements: &mut Vec<Requirement>) {
    let words: Vec<String> = current
        .split_whitespace()
        .map(fold_search_text)
        .filter(|word| !word.is_empty())
        .collect();
    if !words.is_empty() {
        requirements.push(Requirement::Phrase(words));
    }
    current.clear();
}

fn find_text_requirement(text: &Text, requirement: &CompiledRequirement) -> Option<(usize, usize)> {
    if !text.ascii() {
        return find_requirement(&text.folded, requirement);
    }
    match requirement {
        CompiledRequirement::Term {
            finder,
            term,
            len,
            ascii,
        } => {
            if text.metadata.as_ref().is_some_and(|metadata| {
                !ascii_term_pairs_present(&metadata.word_pairs, term.as_bytes())
            }) {
                return None;
            }
            find_ascii_case_insensitive(
                &text.original,
                term,
                finder,
                *ascii,
                text.metadata
                    .as_ref()
                    .map(|metadata| metadata.byte_presence),
            )
            .map(|at| (at, at + *len))
        }
        CompiledRequirement::Phrase {
            first_finder,
            first,
            first_len,
            first_ascii,
            rest,
        } => {
            if text.metadata.as_ref().is_some_and(|metadata| {
                !ascii_phrase_parts_present(&metadata.word_pairs, first, rest)
            }) {
                return None;
            }
            find_ascii_phrase(
                &text.original,
                first,
                first_finder,
                *first_len,
                *first_ascii,
                rest,
                text.metadata
                    .as_ref()
                    .map(|metadata| metadata.byte_presence),
            )
        }
    }
}

fn find_ascii_case_insensitive(
    text: &str,
    needle: &str,
    finder: &Finder<'_>,
    ascii: AsciiNeedle,
    byte_presence: Option<u128>,
) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if !needle.is_ascii() {
        return None;
    }
    let bytes = text.as_bytes();
    let needle_bytes = needle.as_bytes();
    if needle_bytes.len() > bytes.len() {
        return None;
    }
    if byte_presence.is_some_and(|presence| !ascii_needle_present(presence, needle_bytes)) {
        return None;
    }
    if !ascii.alphabetic {
        return finder.find(bytes);
    }
    find_ascii_case_insensitive_scalar(bytes, needle_bytes, ascii)
}

#[inline(always)]
const fn word_indexes() -> [u8; 256] {
    let mut indexes = [WORD_SENTINEL; 256];
    let mut byte = 0;
    while byte < 256 {
        indexes[byte] = ascii_word_index_value(byte as u8);
        byte += 1;
    }
    indexes
}

const fn ascii_word_index_value(byte: u8) -> u8 {
    let lower = byte | 0x20;
    let alpha = lower.wrapping_sub(b'a');
    if alpha < 26 {
        alpha
    } else {
        let digit = byte.wrapping_sub(b'0');
        if digit < 10 {
            digit + 26
        } else if byte == b'_' {
            36
        } else {
            WORD_SENTINEL
        }
    }
}

fn ascii_word_index(byte: u8) -> Option<usize> {
    let index = ascii_word_index_value(byte);
    (index != WORD_SENTINEL).then_some(usize::from(index))
}

#[inline(always)]
fn mark_word_pair_indexes(pairs: &mut [u64; WORD_ALPHABET], first: u8, second: u8) {
    pairs[usize::from(first.min(WORD_SENTINEL - 1))] |= 1_u64 << second.min(WORD_SENTINEL - 1);
}

fn word_pair_present(pairs: &[u64; WORD_ALPHABET], first: u8, second: u8) -> bool {
    match (ascii_word_index(first), ascii_word_index(second)) {
        (Some(first), Some(second)) => pairs[first] & (1_u64 << second) != 0,
        _ => false,
    }
}

fn scan_word_pairs(bytes: &[u8], pairs: &mut [u64; WORD_ALPHABET]) {
    let mut previous_token_end = None;
    let mut previous = WORD_SENTINEL;
    for byte in bytes.iter().copied() {
        let index = ascii_word_index_value(byte);
        if index != WORD_SENTINEL {
            if previous != WORD_SENTINEL {
                mark_word_pair_indexes(pairs, previous, index);
            } else if let Some(last) = previous_token_end {
                mark_word_pair_indexes(pairs, last, index);
            }
        } else if previous != WORD_SENTINEL {
            previous_token_end = Some(previous);
        }
        previous = index;
    }
}

fn ascii_term_pairs_present(pairs: &[u64; WORD_ALPHABET], needle: &[u8]) -> bool {
    if !needle.is_ascii() {
        return true;
    }
    needle.windows(2).all(|pair| {
        if ascii_word_index(pair[0]).is_some() && ascii_word_index(pair[1]).is_some() {
            word_pair_present(pairs, pair[0], pair[1])
        } else {
            true
        }
    })
}

fn ascii_phrase_parts_present(pairs: &[u64; WORD_ALPHABET], first: &str, rest: &[String]) -> bool {
    if !ascii_term_pairs_present(pairs, first.as_bytes()) {
        return false;
    }
    let mut previous = first;
    for word in rest {
        if !ascii_term_pairs_present(pairs, word.as_bytes()) {
            return false;
        }
        let transition_required = match (previous.as_bytes().last(), word.as_bytes().first()) {
            (Some(last), Some(first))
                if ascii_word_index(*last).is_some() && ascii_word_index(*first).is_some() =>
            {
                word_pair_present(pairs, *last, *first)
            }
            _ => true,
        };
        if !transition_required {
            return false;
        }
        previous = word;
    }
    true
}

fn ascii_phrase_pairs_present(pairs: &[u64; WORD_ALPHABET], words: &[String]) -> bool {
    let Some((first, rest)) = words.split_first() else {
        return true;
    };
    ascii_phrase_parts_present(pairs, first, rest)
}

fn ascii_byte_present(presence: u128, byte: u8) -> bool {
    byte.is_ascii() && presence & (1_u128 << byte) != 0
}

fn ascii_needle_present(presence: u128, needle: &[u8]) -> bool {
    if !needle.is_ascii() {
        return true;
    }
    needle.iter().all(|byte| {
        if byte.is_ascii_alphabetic() {
            ascii_byte_present(presence, byte.to_ascii_lowercase())
                || ascii_byte_present(presence, byte.to_ascii_uppercase())
        } else {
            ascii_byte_present(presence, *byte)
        }
    })
}

fn find_ascii_case_insensitive_scalar(
    bytes: &[u8],
    needle: &[u8],
    ascii: AsciiNeedle,
) -> Option<usize> {
    if needle.len() == 1 {
        return memchr::memchr2(ascii.lower, ascii.upper, bytes);
    }
    for position in memchr::memchr2_iter(ascii.lower, ascii.upper, bytes) {
        let Some(start) = position.checked_sub(ascii.pivot) else {
            continue;
        };
        let end = start + needle.len();
        if end <= bytes.len() && bytes[start..end].eq_ignore_ascii_case(needle) {
            return Some(start);
        }
    }
    None
}

fn ascii_frequency_class(byte: u8) -> u8 {
    match byte.to_ascii_lowercase() {
        b' ' | b'e' | b't' => 0,
        b'a' | b'o' | b'i' | b'n' => 1,
        b's' | b'h' | b'r' => 2,
        b'd' | b'l' | b'u' => 3,
        b'c' | b'm' | b'w' => 4,
        b'f' | b'g' | b'y' | b'p' | b'b' => 5,
        b'v' | b'k' | b'0'..=b'9' => 6,
        b'j' | b'x' | b'q' | b'z' => 7,
        b'_' | b'-' | b'/' | b'.' | b':' => 8,
        _ => 9,
    }
}

fn ascii_word_byte(byte: Option<u8>) -> bool {
    byte.is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn ascii_boundary_before(text: &[u8], at: usize) -> bool {
    !ascii_word_byte(at.checked_sub(1).and_then(|index| text.get(index)).copied())
}

fn ascii_boundary_after(text: &[u8], at: usize) -> bool {
    !ascii_word_byte(text.get(at).copied())
}

fn skip_ascii_non_word(text: &[u8], mut at: usize) -> usize {
    while at < text.len() && !ascii_word_byte(Some(text[at])) {
        at += 1;
    }
    at
}

fn find_ascii_phrase(
    text: &str,
    first: &str,
    first_finder: &Finder<'_>,
    first_len: usize,
    first_ascii: AsciiNeedle,
    rest: &[String],
    byte_presence: Option<u128>,
) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    if byte_presence.is_some_and(|presence| {
        !ascii_needle_present(presence, first.as_bytes())
            || rest
                .iter()
                .any(|word| !ascii_needle_present(presence, word.as_bytes()))
    }) {
        return None;
    }
    let mut offset = 0;
    while let Some(relative) =
        find_ascii_case_insensitive(&text[offset..], first, first_finder, first_ascii, None)
    {
        let start = offset + relative;
        if !ascii_boundary_before(bytes, start) {
            offset = start + first_len.max(1);
            continue;
        }
        let mut end = start + first_len;
        let mut matched = ascii_boundary_after(bytes, end);
        if matched {
            for word in rest {
                end = skip_ascii_non_word(bytes, end);
                let word_end = end + word.len();
                if word_end > bytes.len()
                    || !bytes[end..word_end].eq_ignore_ascii_case(word.as_bytes())
                {
                    matched = false;
                    break;
                }
                end = word_end;
                if !ascii_boundary_after(bytes, end) {
                    matched = false;
                    break;
                }
            }
        }
        if matched {
            return Some((start, end));
        }
        offset = start + first_len.max(1);
    }
    None
}

fn find_requirement(text: &str, requirement: &CompiledRequirement) -> Option<(usize, usize)> {
    match requirement {
        CompiledRequirement::Term { finder, len, .. } => {
            finder.find(text.as_bytes()).map(|at| (at, at + *len))
        }
        CompiledRequirement::Phrase {
            first_finder,
            first_len,
            rest,
            ..
        } => find_phrase(text, first_finder, *first_len, rest),
    }
}

fn find_phrase(
    text: &str,
    first_finder: &Finder<'_>,
    first_len: usize,
    rest: &[String],
) -> Option<(usize, usize)> {
    let mut offset = 0;
    while let Some(relative) = first_finder.find(&text.as_bytes()[offset..]) {
        let start = offset + relative;
        if !word_boundary_before(text, start) {
            offset = start + first_len.max(1);
            continue;
        }
        let mut end = start + first_len;
        let mut matched = word_boundary_after(text, end);
        if matched {
            for word in rest {
                end = skip_non_word(text, end);
                if !text[end..].starts_with(word.as_str()) {
                    matched = false;
                    break;
                }
                end += word.len();
                if !word_boundary_after(text, end) {
                    matched = false;
                    break;
                }
            }
        }
        if matched {
            return Some((start, end));
        }
        offset = start + first_len.max(1);
    }
    None
}

fn is_word_char(char: Option<char>) -> bool {
    char.is_some_and(|char| char.is_alphanumeric() || char == '_')
}

fn word_boundary_before(text: &str, at: usize) -> bool {
    !is_word_char(text.get(..at).and_then(|prefix| prefix.chars().next_back()))
}

fn word_boundary_after(text: &str, at: usize) -> bool {
    !is_word_char(text.get(at..).and_then(|suffix| suffix.chars().next()))
}

fn skip_non_word(text: &str, mut at: usize) -> usize {
    while let Some(char) = text.get(at..).and_then(|suffix| suffix.chars().next()) {
        if is_word_char(Some(char)) {
            break;
        }
        at += char.len_utf8();
    }
    at
}

fn make_snippet(text: &str, at: usize, len: usize) -> String {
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
    use std::path::{Path, PathBuf};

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
            Source::Cursor { .. } => (
                AccountSlot::CursorMain,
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
                Source::Devin { .. } | Source::Cursor { .. } => item.clone(),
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
    #[ignore = "manual timing and peak RSS measurement"]
    fn large_history_refresh() {
        let mut fixture = fixture(1);
        let path = &fixture.paths[0];
        let block = format!("{}\n", "x".repeat(65535));
        let mut file = std::fs::File::create(path).unwrap();
        for _ in 0..2048 {
            file.write_all(block.as_bytes()).unwrap();
        }
        drop(file);
        append_to(
            path,
            &codex_line("user", &format!("é{}", "a".repeat(4 * 1024 * 1024))),
        );
        let mut index = SearchIndex::new();
        let start = std::time::Instant::now();
        index.refresh(&fixture.found);
        eprintln!("build {:?}", start.elapsed());
        let start = std::time::Instant::now();
        for i in 0..50 {
            fixture.found[0].title = format!("rename {i}");
            assert_eq!(index.refresh(&fixture.found).unchanged, 2);
        }
        eprintln!("50 renames {:?}", start.elapsed());
        let start = std::time::Instant::now();
        for _ in 0..10 {
            assert!(index.search("absent", 1).is_empty());
        }
        eprintln!("10 misses {:?}", start.elapsed());
        append_to(path, &codex_line("assistant", "new content"));
        let start = std::time::Instant::now();
        assert_eq!(index.refresh(&fixture.found).appended, 1);
        eprintln!("append {:?}", start.elapsed());
        assert_eq!(index.search("new content", 1).len(), 1);
    }

    #[test]
    fn split_records_survive_renames_and_multiple_appends() {
        let mut fixture = fixture(1);
        let path = &fixture.paths[0];
        let first = codex_line("user", &format!("{} original", "x".repeat(70000)));
        std::fs::write(path, &first).unwrap();
        let mut index = SearchIndex::new();
        index.refresh(&fixture.found);
        let id = fixture.found[0].session_id();
        let buffer = index.docs[&id].committed.original.as_ptr();
        fixture.found[0].title = "Renamed Café".into();
        assert_eq!(index.refresh(&fixture.found).bytes_read, 0);
        assert_eq!(index.docs[&id].committed.original.as_ptr(), buffer);
        assert!(index.search("renamed", 1)[0].title_match);

        let second = codex_line("assistant", &format!("{} pending", "y".repeat(80000)));
        append_to(path, second.trim_end());
        assert_eq!(index.refresh(&fixture.found).appended, 1);
        assert_eq!(index.search("pending", 1).len(), 1);
        append_to(path, "\n");
        assert_eq!(index.refresh(&fixture.found).appended, 1);
        append_to(path, &codex_line("user", "latest"));
        assert_eq!(index.refresh(&fixture.found).appended, 1);
        assert_matches_uncached(
            &mut index,
            &fixture.found,
            &["original", "pending", "latest"],
        );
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
    fn unquoted_words_can_be_apart_and_quoted_words_must_stay_together() {
        let dir = tempfile::tempdir().unwrap();
        let cases = [
            ("apart", "missing notes. The osprey files are elsewhere"),
            ("together", "the Missing osprey files turned up"),
            ("wrapped", "still missing,    osprey   files"),
            ("inflected", "the missing osprey filesystem turned up"),
        ];
        let mut list = Vec::new();
        for (index, (name, text)) in cases.iter().enumerate() {
            let path = dir.path().join(format!("{name}.jsonl"));
            std::fs::write(&path, codex_line("user", text)).unwrap();
            list.push(found(
                Source::Codex(path),
                name,
                &format!("Neutral {index}"),
            ));
        }
        let mut index = SearchIndex::new();
        index.refresh(&list);
        let mut titles = |query: &str| {
            let mut titles: Vec<_> = index
                .search(query, 10)
                .into_iter()
                .map(|hit| hit.title)
                .collect();
            titles.sort();
            titles
        };
        assert_eq!(
            titles("missing osprey files"),
            vec![
                "Neutral 0".to_string(),
                "Neutral 1".to_string(),
                "Neutral 2".to_string(),
                "Neutral 3".to_string(),
            ]
        );
        assert_eq!(
            titles("\"missing osprey files\""),
            vec!["Neutral 1".to_string(), "Neutral 2".to_string()]
        );
        assert_eq!(
            titles("missing \"osprey files\""),
            vec![
                "Neutral 0".to_string(),
                "Neutral 1".to_string(),
                "Neutral 2".to_string(),
            ]
        );
    }

    #[test]
    fn quote_characters_inside_a_word_stay_literal() {
        assert_eq!(
            parse_requirements(r#"type="message" "osprey files""#),
            vec![
                Requirement::Term(r#"type="message""#.into()),
                Requirement::Phrase(vec!["osprey".into(), "files".into()]),
            ]
        );
    }

    #[test]
    fn cold_refresh_leaves_pair_metadata_lazy_until_the_first_cached_search() {
        let fixture = fixture(4);
        let mut index = SearchIndex::new();
        index.refresh(&fixture.found);
        assert!(index.metadata_dirty);
        assert!(
            index
                .docs
                .values()
                .all(|doc| doc.committed.metadata.is_none() && doc.pending.metadata.is_none())
        );

        index.search("retry", 10);
        assert!(!index.metadata_dirty);
        assert!(
            index
                .docs
                .values()
                .all(|doc| doc.committed.metadata.is_some() && doc.pending.metadata.is_some())
        );

        index.refresh(&fixture.found);
        assert!(!index.metadata_dirty);
    }

    #[test]
    fn uncached_search_does_not_build_pair_metadata() {
        let fixture = fixture(4);
        let mut index = SearchIndex::without_metadata();
        index.refresh(&fixture.found);
        assert_eq!(index.search("retry", 10).len(), 4);
        assert!(
            index
                .docs
                .values()
                .all(|doc| doc.committed.metadata.is_none() && doc.pending.metadata.is_none())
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
    fn a_middle_only_rewrite_with_an_append_is_rebuilt() {
        let fixture = fixture(1);
        let path = &fixture.paths[0];
        let mut text = String::new();
        for line in 0..120 {
            text.push_str(&codex_line("assistant", &format!("filler line {line:04}")));
        }
        text.push_str(&codex_line("user", "middle monday"));
        for line in 120..240 {
            text.push_str(&codex_line("assistant", &format!("filler line {line:04}")));
        }
        std::fs::write(path, &text).unwrap();
        let mut index = SearchIndex::new();
        index.refresh(&refound(&fixture.found));
        let rewritten = text.replacen("middle monday", "middle friday", 1)
            + &codex_line("user", "appended tail");
        std::fs::write(path, &rewritten).unwrap();
        let found = refound(&fixture.found);
        let stats = index.refresh(&found);
        assert_eq!(stats.rebuilt, 1);
        assert_matches_uncached(
            &mut index,
            &found,
            &["middle monday", "middle friday", "appended tail"],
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
    fn cached_folding_matches_whole_transcript_across_appends() {
        let mut text = Text::default();
        text.push("Café Σ");
        let mut tail = Text::default();
        tail.push("\u{301}Resume\u{301} Σίγμα");
        tail.push("ASCII");
        text.extend(tail);
        assert_eq!(text.folded, fold_search_text(&text.original));

        let mut ascii_tail = Text::default();
        ascii_tail.push("MixedCase ASCII");
        text.extend(ascii_tail);
        assert_eq!(text.folded, fold_search_text(&text.original));
    }

    #[test]
    fn ascii_word_index_values_match_the_ascii_word_alphabet() {
        for byte in 0..=u8::MAX {
            let expected = match byte {
                b'a'..=b'z' => Some(byte - b'a'),
                b'A'..=b'Z' => Some(byte - b'A'),
                b'0'..=b'9' => Some(byte - b'0' + 26),
                b'_' => Some(36),
                _ => None,
            };
            assert_eq!(
                ascii_word_index(byte),
                expected.map(usize::from),
                "byte={byte}"
            );
        }
    }

    #[test]
    fn folded_text_presence_covers_unicode_and_later_ascii() {
        let mut text = Text::default();
        text.push("Æther");
        text.ensure_metadata();
        assert!(word_pair_present(
            &text.metadata.as_ref().unwrap().word_pairs,
            b'a',
            b'e'
        ));
        text.push("zqxunique");
        assert!(ascii_byte_present(
            text.metadata.as_ref().unwrap().byte_presence,
            b'z'
        ));
        assert!(ascii_byte_present(
            text.metadata.as_ref().unwrap().byte_presence,
            b'q'
        ));
        assert!(word_pair_present(
            &text.metadata.as_ref().unwrap().word_pairs,
            b'z',
            b'q'
        ));

        let mut tail = Text::default();
        tail.push("qyzztail");
        text.extend(tail);
        assert!(word_pair_present(
            &text.metadata.as_ref().unwrap().word_pairs,
            b'q',
            b'y'
        ));
        assert!(word_pair_present(
            &text.metadata.as_ref().unwrap().word_pairs,
            b'z',
            b'z'
        ));
    }

    fn find_indexed_ascii(text: &str, needle: &str, from: usize) -> Option<usize> {
        let finder = Finder::new(needle.as_bytes()).into_owned();
        let mut presence = 0;
        mark_ascii_bytes(&mut presence, text.as_bytes());
        find_ascii_case_insensitive(
            &text[from..],
            needle,
            &finder,
            AsciiNeedle::new(needle),
            Some(presence),
        )
        .map(|at| at + from)
    }

    #[test]
    fn index_byte_presence_includes_titles_and_resets_after_removals() {
        let fixture = fixture(1);
        let mut found_list = fixture.found.clone();
        found_list[0].title = "zztitle".into();
        append_to(&fixture.paths[0], &codex_line("user", "transcript qzxbyte"));

        let mut index = SearchIndex::new();
        index.refresh(&found_list);
        index.ensure_metadata();
        assert!(ascii_byte_present(index.byte_presence, b'z'));
        assert!(ascii_byte_present(index.byte_presence, b'q'));
        assert!(ascii_byte_present(index.byte_presence, b'x'));
        assert!(
            index
                .search("zztitle", 10)
                .iter()
                .any(|hit| hit.title_match)
        );

        index.refresh(&[]);
        index.ensure_metadata();
        assert_eq!(index.byte_presence, 0);
        assert!(index.word_pairs.iter().all(|pairs| *pairs == 0));
    }

    #[test]
    fn ascii_word_pairs_skip_present_byte_misses() {
        let fixture = fixture(1);
        let mut index = SearchIndex::new();
        index.refresh(&fixture.found);
        for query in ["backtrack", "\"parser filler\""] {
            assert_eq!(
                index.search(query, 10),
                search_uncached(&fixture.found, query, 10)
            );
        }
        assert!(index.search("backtrack", 10).is_empty());
    }

    #[test]
    fn ascii_word_pairs_do_not_hide_phrases_across_appends() {
        let fixture = fixture(1);
        let mut index = SearchIndex::new();
        index.refresh(&fixture.found);
        append_to(&fixture.paths[0], &codex_line("user", "boundary"));
        let found = refound(&fixture.found);
        index.refresh(&found);
        append_to(&fixture.paths[0], &codex_line("assistant", "crossing"));
        let found = refound(&fixture.found);
        index.refresh(&found);
        assert_eq!(index.search("\"boundary crossing\"", 10).len(), 1);
        assert_eq!(
            index.search("\"boundary crossing\"", 10),
            search_uncached(&found, "\"boundary crossing\"", 10)
        );
    }

    #[test]
    fn ascii_byte_presence_search_returns_an_earlier_mixed_case_match() {
        let prefix = "x".repeat(70);
        let text = format!("{prefix}aBc filler abc");
        assert_eq!(find_indexed_ascii(&text, "abc", 0), Some(70));
        assert_eq!(find_indexed_ascii(&text, "abc", 71), Some(81));
        assert_eq!(find_indexed_ascii(&text, "missing-zq", 0), None);
    }

    #[test]
    fn ascii_byte_presence_search_matches_a_naive_scan_on_mixed_case_inputs() {
        let alphabet = b"aAbBxX z";
        let mut state = 0x9e3779b97f4a7c15_u64;
        let mut random = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for case in 0..500 {
            let text_len = (random() % 80) as usize + 1;
            let text: String = (0..text_len)
                .map(|_| alphabet[(random() % alphabet.len() as u64) as usize] as char)
                .collect();
            let needle_len = (random() % 5) as usize + 1;
            let needle: String = (0..needle_len)
                .map(|_| b"abxz"[(random() % 4) as usize] as char)
                .collect();
            let from = (random() % (text_len as u64 + 1)) as usize;
            let expected = (needle.len() <= text.len().saturating_sub(from))
                .then(|| {
                    (from..=text.len() - needle.len()).find(|start| {
                        text.as_bytes()[*start..*start + needle.len()]
                            .eq_ignore_ascii_case(needle.as_bytes())
                    })
                })
                .flatten();
            assert_eq!(
                find_indexed_ascii(&text, &needle, from),
                expected,
                "case={case} text={text:?} needle={needle:?} from={from}"
            );
        }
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
        assert_eq!(hits[1].snippet.as_deref(), Some("Überprüfe den Café"));
        assert_eq!(index.search("CAFÉ", 1).len(), 1);
        let unaccented = index.search("uberprufe", 10);
        assert_eq!(unaccented.len(), 2);
        assert!(unaccented[0].title_match);
        assert!(
            unaccented
                .iter()
                .any(|hit| hit.snippet.as_deref() == Some("Überprüfe den Café"))
        );
        assert_eq!(index.search("cafe\u{301}", 10).len(), 2);
    }
}

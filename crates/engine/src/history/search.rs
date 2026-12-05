#[cfg(test)]
use super::load;
use super::{
    FileFingerprint, Found, MAX_EVENTS, MAX_HISTORY_LINE_BYTES, Source, claude, codex, devin,
    load_with_truncation,
};
use chrono::{DateTime, Utc};
use hl_core::{AgentEvent, HistorySearchHit, SessionId, ToolContent};
use rayon::prelude::*;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hasher};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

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
    pub bytes_read: u64,
}

#[derive(Default)]
pub struct SearchIndex {
    docs: HashMap<SessionId, Doc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Text {
    original: String,
    folded: String,
}

impl Text {
    fn push(&mut self, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        self.original.push_str(text);
        self.original.push('\n');
        let start = self.folded.len();
        self.folded.push_str(text);
        self.folded.push('\n');
        self.folded[start..].make_ascii_lowercase();
    }

    fn extend(&mut self, other: Text) {
        if self.original.is_empty() {
            *self = other;
        } else {
            self.original.push_str(&other.original);
            self.folded.push_str(&other.folded);
        }
    }

    fn len(&self) -> usize {
        self.original.len()
    }
}

#[derive(Clone, Debug)]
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
                        (doc.title != found.title || doc.updated_at != found.updated_at)
                            .then(|| retitle(doc.clone(), found))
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
            stats.bytes_read += delta.bytes_read;
            if let Some(doc) = doc {
                self.docs.insert(doc.session, doc);
            }
        }
        stats
    }

    pub fn search(&self, query: &str, limit: usize) -> Vec<SearchHit> {
        let query = query.trim();
        if query.is_empty() || limit == 0 {
            return Vec::new();
        }
        let matcher = Matcher::new(query);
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

pub fn search_uncached(found: &[Found], query: &str, limit: usize) -> Vec<SearchHit> {
    let mut index = SearchIndex::new();
    index.refresh(found);
    index.search(query, limit)
}

const MATCH_CACHE_FILE: &str = "match-signatures-v1.bin";
const MATCH_CACHE_MAGIC: &[u8; 8] = b"HLSIG001";
const MATCH_CACHE_ENTRY_LIMIT: usize = 2048;
const COUNT_CACHE_FILE: &str = "match-counts-v1.bin";
const COUNT_CACHE_MAGIC: &[u8; 8] = b"HLCNT001";
const COUNT_CACHE_ENTRY_LIMIT: usize = 4096;
const TEXT_CACHE_DIR: &str = "text-v1";
const TEXT_CACHE_MAGIC: &[u8; 8] = b"HLTEXT03";
const TEXT_CACHE_ENTRY_LIMIT: usize = 2048;
const TEXT_CACHE_BYTES_LIMIT: u64 = 256 * 1024 * 1024;
const TEXT_CACHE_ENTRY_BYTES_LIMIT: u64 = 64 * 1024 * 1024;
// Small files are cheaper to reparse than to compress, write, and re-read as
// per-file cache entries, so the compressed document cache is only written
// once a transcript is large enough to amortize that cost. Tests keep the
// cache unconditional so small fixtures still exercise the format.
#[cfg(test)]
const TEXT_CACHE_MIN_SOURCE_BYTES: u64 = 0;
#[cfg(not(test))]
const TEXT_CACHE_MIN_SOURCE_BYTES: u64 = 64 * 1024;
const BIGRAM_WORDS: usize = 1024;
const BYTE_WORDS: usize = 4;

#[derive(Clone)]
struct Signature {
    bigrams: [u64; BIGRAM_WORDS],
    bytes: [u64; BYTE_WORDS],
}

impl Default for Signature {
    fn default() -> Self {
        Self {
            bigrams: [0; BIGRAM_WORDS],
            bytes: [0; BYTE_WORDS],
        }
    }
}

impl Signature {
    fn add(&mut self, text: &str) {
        let bytes = text.as_bytes();
        for (index, byte) in bytes.iter().enumerate() {
            self.bytes[usize::from(byte / 64)] |= 1_u64 << (byte % 64);
            if let Some(next) = bytes.get(index + 1) {
                let bigram = (usize::from(*byte) << 8) | usize::from(*next);
                self.bigrams[bigram / 64] |= 1_u64 << (bigram % 64);
            }
        }
    }

    fn may_contain(&self, text: &str) -> bool {
        let bytes = text.as_bytes();
        bytes
            .iter()
            .all(|byte| self.bytes[usize::from(byte / 64)] & (1_u64 << (byte % 64)) != 0)
            && bytes.windows(2).all(|pair| {
                let bigram = (usize::from(pair[0]) << 8) | usize::from(pair[1]);
                self.bigrams[bigram / 64] & (1_u64 << (bigram % 64)) != 0
            })
    }
}

type CachedParse = (PathBuf, CachedSignature);

#[derive(Clone)]
struct CachedSignature {
    fingerprint: FileFingerprint,
    signature: Signature,
}

#[derive(Default)]
struct MatchSignatureCache {
    entries: HashMap<u128, CachedSignature>,
}

impl MatchSignatureCache {
    fn load(cache_dir: &Path) -> Self {
        let Ok(bytes) = std::fs::read(cache_dir.join(MATCH_CACHE_FILE)) else {
            return Self::default();
        };
        Self::decode(&bytes).unwrap_or_default()
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let mut cursor = Cursor::new(bytes);
        if cursor.take(8)? != MATCH_CACHE_MAGIC {
            return None;
        }
        let count = cursor.u32()? as usize;
        let mut entries = HashMap::with_capacity(count);
        for _ in 0..count {
            let path_key = cursor.u128()?;
            let fingerprint = FileFingerprint {
                len: cursor.u64()?,
                modified_secs: cursor.i64()?,
                modified_nanos: cursor.u32()?,
            };
            let mut signature = Signature::default();
            for word in &mut signature.bigrams {
                *word = cursor.u64()?;
            }
            for word in &mut signature.bytes {
                *word = cursor.u64()?;
            }
            entries.insert(
                path_key,
                CachedSignature {
                    fingerprint,
                    signature,
                },
            );
        }
        Some(Self { entries })
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(16 + self.entries.len() * 8500);
        out.extend_from_slice(MATCH_CACHE_MAGIC);
        push_u32(&mut out, self.entries.len() as u32);
        let mut entries: Vec<_> = self.entries.iter().collect();
        entries.sort_by_key(|(path_key, _)| *path_key);
        for (path_key, cached) in entries {
            push_u128(&mut out, *path_key);
            push_u64(&mut out, cached.fingerprint.len);
            push_i64(&mut out, cached.fingerprint.modified_secs);
            push_u32(&mut out, cached.fingerprint.modified_nanos);
            for word in cached.signature.bigrams {
                push_u64(&mut out, word);
            }
            for word in cached.signature.bytes {
                push_u64(&mut out, word);
            }
        }
        out
    }

    fn save(&self, cache_dir: &Path) {
        if std::fs::create_dir_all(cache_dir).is_err() {
            return;
        }
        let Ok(mut temporary) = tempfile::NamedTempFile::new_in(cache_dir) else {
            return;
        };
        use std::io::Write as _;
        if temporary.write_all(&self.encode()).is_ok() {
            let _ = temporary.persist(cache_dir.join(MATCH_CACHE_FILE));
        }
    }

    fn prune(&mut self) {
        if self.entries.len() <= MATCH_CACHE_ENTRY_LIMIT {
            return;
        }
        let mut keys: Vec<_> = self.entries.keys().cloned().collect();
        keys.sort();
        for key in keys
            .into_iter()
            .take(self.entries.len() - MATCH_CACHE_ENTRY_LIMIT)
        {
            self.entries.remove(&key);
        }
    }
}

struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(count)?;
        let bytes = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(bytes)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn i64(&mut self) -> Option<i64> {
        Some(i64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn u128(&mut self) -> Option<u128> {
        Some(u128::from_le_bytes(self.take(16)?.try_into().ok()?))
    }
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_i64(out: &mut Vec<u8>, value: i64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u128(out: &mut Vec<u8>, value: u128) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn path_key(path: &Path) -> u128 {
    let digest = Sha256::digest(path.as_os_str().as_encoded_bytes());
    u128::from_le_bytes(digest[..16].try_into().unwrap_or_default())
}

struct CachedCount {
    fingerprint: FileFingerprint,
    count: usize,
}

#[derive(Default)]
struct MatchCountCache {
    entries: HashMap<(u128, u128), CachedCount>,
}

impl MatchCountCache {
    fn load(dir: &Path) -> Self {
        let Ok(bytes) = std::fs::read(dir.join(COUNT_CACHE_FILE)) else {
            return Self::default();
        };
        let mut cursor = Cursor::new(&bytes);
        if cursor.take(COUNT_CACHE_MAGIC.len()) != Some(COUNT_CACHE_MAGIC.as_slice()) {
            return Self::default();
        }
        let Some(count) = cursor.u32() else {
            return Self::default();
        };
        let mut entries = HashMap::with_capacity(count as usize);
        for _ in 0..count {
            let Some(path_key) = cursor.u128() else {
                return Self::default();
            };
            let Some(query_key) = cursor.u128() else {
                return Self::default();
            };
            let Some(len) = cursor.u64() else {
                return Self::default();
            };
            let Some(modified_secs) = cursor.i64() else {
                return Self::default();
            };
            let Some(modified_nanos) = cursor.u32() else {
                return Self::default();
            };
            let Some(count) = cursor.u64() else {
                return Self::default();
            };
            entries.insert(
                (path_key, query_key),
                CachedCount {
                    fingerprint: FileFingerprint {
                        len,
                        modified_secs,
                        modified_nanos,
                    },
                    count: count as usize,
                },
            );
        }
        if cursor.at == cursor.bytes.len() {
            Self { entries }
        } else {
            Self::default()
        }
    }

    fn save(&self, dir: &Path) {
        if std::fs::create_dir_all(dir).is_err() {
            return;
        }
        let mut out = Vec::new();
        out.extend_from_slice(COUNT_CACHE_MAGIC);
        push_u32(&mut out, self.entries.len() as u32);
        let mut entries: Vec<_> = self.entries.iter().collect();
        entries.sort_by_key(|(key, _)| *key);
        for ((path_key, query_key), cached) in entries {
            push_u128(&mut out, *path_key);
            push_u128(&mut out, *query_key);
            push_u64(&mut out, cached.fingerprint.len);
            push_i64(&mut out, cached.fingerprint.modified_secs);
            push_u32(&mut out, cached.fingerprint.modified_nanos);
            push_u64(&mut out, cached.count as u64);
        }
        let Ok(mut temporary) = tempfile::NamedTempFile::new_in(dir) else {
            return;
        };
        use std::io::Write;
        if temporary.write_all(&out).is_ok() {
            let _ = temporary.persist(dir.join(COUNT_CACHE_FILE));
        }
    }

    fn prune(&mut self) {
        while self.entries.len() > COUNT_CACHE_ENTRY_LIMIT {
            let Some(oldest) = self.entries.keys().next().copied() else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }
}

fn query_key(query: &str) -> u128 {
    let digest = Sha256::digest(query.as_bytes());
    u128::from_le_bytes(digest[..16].try_into().unwrap_or_default())
}

struct SearchDocument {
    lengths: Vec<u64>,
    text: String,
    ends_text: bool,
    complete: bool,
}

impl Default for SearchDocument {
    fn default() -> Self {
        Self {
            lengths: Vec::new(),
            text: String::new(),
            ends_text: false,
            complete: true,
        }
    }
}

impl SearchDocument {
    fn push_event_with_prefix(
        &mut self,
        event: &AgentEvent,
        prefix: &str,
    ) -> std::ops::Range<usize> {
        let start = self.text.len();
        self.text.push_str(prefix);
        event.write_search_text_lowercase(&mut self.text);
        let end = self.text.len();
        self.lengths.push((end - start) as u64);
        if !matches!(event, AgentEvent::TurnEnded(_)) {
            self.ends_text = matches!(event, AgentEvent::TextDelta(_));
        }
        start..end
    }

    fn push_event(&mut self, event: &AgentEvent) -> std::ops::Range<usize> {
        self.push_event_with_prefix(event, "")
    }

    fn add(&mut self, text: &str) {
        self.lengths.push(text.len() as u64);
        self.text.push_str(text);
    }

    #[cfg(test)]
    fn add_event(&mut self, event: &AgentEvent) {
        self.push_event(event);
    }

    fn count(&self, query: &str) -> usize {
        if query.is_empty() {
            return self.lengths.len();
        }
        let finder = memchr::memmem::Finder::new(query.as_bytes());
        let mut offset = 0;
        let mut count = 0;
        for length in &self.lengths {
            let end = offset + *length as usize;
            count += usize::from(finder.find(&self.text.as_bytes()[offset..end]).is_some());
            offset = end;
        }
        count
    }
}

fn text_cache_path(dir: &Path, key: u128) -> PathBuf {
    dir.join(TEXT_CACHE_DIR).join(format!("{key:032x}"))
}

struct CachedDocument {
    fingerprint: FileFingerprint,
    content_hash: [u8; 32],
    document: SearchDocument,
}

fn read_document_cache_any(dir: &Path, key: u128) -> Option<CachedDocument> {
    let bytes = std::fs::read(text_cache_path(dir, key)).ok()?;
    let mut cursor = Cursor::new(&bytes);
    if cursor.take(TEXT_CACHE_MAGIC.len())? != TEXT_CACHE_MAGIC {
        return None;
    }
    let fingerprint = FileFingerprint {
        len: cursor.u64()?,
        modified_secs: cursor.i64()?,
        modified_nanos: cursor.u32()?,
    };
    let content_hash: [u8; 32] = cursor.take(32)?.try_into().ok()?;
    let events = cursor.u32()? as usize;
    let uncompressed_len = usize::try_from(cursor.u64()?).ok()?;
    let flags = cursor.u32()?;
    if uncompressed_len as u64 > TEXT_CACHE_ENTRY_BYTES_LIMIT {
        return None;
    }
    let mut lengths = Vec::with_capacity(events);
    let mut total = 0usize;
    for _ in 0..events {
        let length = usize::try_from(cursor.u64()?).ok()?;
        total = total.checked_add(length)?;
        lengths.push(length as u64);
    }
    if total != uncompressed_len {
        return None;
    }
    let compressed = cursor.take(cursor.bytes.len().checked_sub(cursor.at)?)?;
    let text =
        String::from_utf8(lz4_flex::block::decompress(compressed, uncompressed_len).ok()?).ok()?;
    (text.len() == uncompressed_len).then_some(CachedDocument {
        fingerprint,
        content_hash,
        document: SearchDocument {
            lengths,
            text,
            ends_text: flags & 1 != 0,
            complete: flags & 2 != 0,
        },
    })
}

#[cfg(test)]
fn read_document_cache(
    dir: &Path,
    key: u128,
    fingerprint: FileFingerprint,
) -> Option<SearchDocument> {
    let cached = read_document_cache_any(dir, key)?;
    (cached.fingerprint == fingerprint).then_some(cached.document)
}

fn write_document_cache(
    dir: &Path,
    key: u128,
    fingerprint: FileFingerprint,
    content_hash: [u8; 32],
    document: &SearchDocument,
) {
    if document.text.len() as u64 > TEXT_CACHE_ENTRY_BYTES_LIMIT
        || std::fs::create_dir_all(dir.join(TEXT_CACHE_DIR)).is_err()
    {
        return;
    }
    let compressed = lz4_flex::block::compress(document.text.as_bytes());
    let mut out = Vec::with_capacity(32 + document.lengths.len() * 8 + compressed.len());
    out.extend_from_slice(TEXT_CACHE_MAGIC);
    push_u64(&mut out, fingerprint.len);
    push_i64(&mut out, fingerprint.modified_secs);
    push_u32(&mut out, fingerprint.modified_nanos);
    out.extend_from_slice(&content_hash);
    push_u32(&mut out, document.lengths.len() as u32);
    push_u64(&mut out, document.text.len() as u64);
    push_u32(
        &mut out,
        u32::from(document.ends_text) | u32::from(document.complete) << 1,
    );
    for length in &document.lengths {
        push_u64(&mut out, *length);
    }
    out.extend_from_slice(&compressed);
    let cache_dir = dir.join(TEXT_CACHE_DIR);
    let Ok(mut temporary) = tempfile::NamedTempFile::new_in(&cache_dir) else {
        return;
    };
    use std::io::Write as _;
    if temporary.write_all(&out).is_ok() {
        let _ = temporary.persist(text_cache_path(dir, key));
    }
}

fn prune_text_cache(dir: &Path) {
    let cache_dir = dir.join(TEXT_CACHE_DIR);
    let Ok(entries) = std::fs::read_dir(&cache_dir) else {
        return;
    };
    let mut entries: Vec<(PathBuf, std::time::SystemTime, u64)> = entries
        .flatten()
        .filter_map(|entry| {
            let metadata = entry.metadata().ok()?;
            metadata.is_file().then(|| {
                (
                    entry.path(),
                    metadata
                        .modified()
                        .unwrap_or(std::time::SystemTime::UNIX_EPOCH),
                    metadata.len(),
                )
            })
        })
        .collect();
    let mut remaining = entries.len();
    let mut total: u64 = entries.iter().map(|(_, _, len)| *len).sum();
    if remaining <= TEXT_CACHE_ENTRY_LIMIT && total <= TEXT_CACHE_BYTES_LIMIT {
        return;
    }
    entries.sort_by_key(|(_, modified, _)| *modified);
    for (path, _, len) in entries {
        if remaining <= TEXT_CACHE_ENTRY_LIMIT && total <= TEXT_CACHE_BYTES_LIMIT {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            remaining = remaining.saturating_sub(1);
            total = total.saturating_sub(len);
        }
    }
}

fn cache_hash(value: u128) -> [u8; 32] {
    let mut out = [0; 32];
    out[..16].copy_from_slice(&value.to_le_bytes());
    out
}

fn hash_file(path: &Path, len: u64) -> Option<[u8; 32]> {
    let file = std::fs::File::open(path).ok()?;
    let mut reader = file.take(len);
    let mut hasher = twox_hash::XxHash3_128::new();
    let mut buffer = vec![0; 256 * 1024];
    let mut total = 0u64;
    loop {
        let read = reader.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        total += read as u64;
        hasher.write(&buffer[..read]);
    }
    (total == len).then(|| cache_hash(hasher.finish_128()))
}

fn read_appendix(
    path: &Path,
    prefix_len: u64,
    total_len: u64,
) -> Option<([u8; 32], [u8; 32], Vec<u8>)> {
    if prefix_len == 0 || prefix_len >= total_len {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let mut reader = file.take(total_len);
    let mut hasher = twox_hash::XxHash3_128::new();
    let mut prefix_hash = None;
    let mut suffix = Vec::new();
    let mut position = 0u64;
    let mut buffer = vec![0; 256 * 1024];
    while position < total_len {
        let read = reader.read(&mut buffer).ok()?;
        if read == 0 {
            return None;
        }
        let chunk = &buffer[..read];
        let end = position + read as u64;
        if position < prefix_len {
            let split = (prefix_len - position).min(read as u64) as usize;
            hasher.write(&chunk[..split]);
            if end >= prefix_len {
                prefix_hash = Some(cache_hash(hasher.clone().finish_128()));
                if split < read {
                    hasher.write(&chunk[split..]);
                    suffix.extend_from_slice(&chunk[split..]);
                }
            }
        } else {
            hasher.write(chunk);
            suffix.extend_from_slice(chunk);
        }
        position = end;
    }
    Some((prefix_hash?, cache_hash(hasher.finish_128()), suffix))
}

fn append_document(
    source: &Source,
    path: &Path,
    cached: CachedDocument,
    current: FileFingerprint,
) -> Option<(SearchDocument, [u8; 32])> {
    let old = cached.fingerprint;
    if current.len <= old.len || !cached.document.complete {
        return None;
    }
    let boundary = read_from(path, old.len - 1, old.len)?;
    if boundary.first() != Some(&b'\n') {
        return None;
    }
    let (prefix_hash, full_hash, suffix) = read_appendix(path, old.len, current.len)?;
    if prefix_hash != cached.content_hash {
        return None;
    }
    let mut document = cached.document;
    let mut events = Vec::new();
    for line in suffix.split(|byte| *byte == b'\n') {
        events.extend(line_events(source, line));
    }
    let had_open_tail = document.lengths.last() == Some(&0);
    if !matches!(events.first(), Some(AgentEvent::UserMessage(_))) && had_open_tail {
        document.lengths.pop();
    }
    let mut event_slots = document.lengths.len();
    for event in events {
        event_slots += 1 + usize::from(matches!(event, AgentEvent::UserMessage(_)));
        let prefix = if matches!(event, AgentEvent::TextDelta(_)) && document.ends_text {
            "\n\n"
        } else {
            ""
        };
        document.push_event_with_prefix(&event, prefix);
    }
    if had_open_tail {
        document.add("");
        event_slots += 1;
    }
    if event_slots > MAX_EVENTS {
        return None;
    }
    Some((document, full_hash))
}

#[allow(clippy::absurd_extreme_comparisons)]
fn count_source(
    source: &Source,
    folded_query: &str,
    cache_dir: &Path,
) -> Result<(usize, Option<CachedParse>), String> {
    let path = match source {
        Source::Codex(path) | Source::Claude(path) => Some(path.clone()),
        Source::Devin { .. } => None,
    };
    let before = path.as_deref().and_then(FileFingerprint::at);
    let (events, truncated) = load_with_truncation(source)?;
    let mut count = 0;
    let mut signature = Signature::default();
    let mut document = SearchDocument {
        complete: !truncated,
        ..SearchDocument::default()
    };
    for event in &events {
        let range = document.push_event(event);
        let text = &document.text[range];
        if text.contains(folded_query) {
            count += 1;
        }
        signature.add(text);
    }
    let cached = path.zip(before).and_then(|(path, before)| {
        let after = FileFingerprint::at(&path)?;
        if after == before {
            let content_hash = hash_file(&path, before.len)?;
            if before.len >= TEXT_CACHE_MIN_SOURCE_BYTES {
                write_document_cache(cache_dir, path_key(&path), before, content_hash, &document);
            }
            Some((
                path,
                CachedSignature {
                    fingerprint: before,
                    signature,
                },
            ))
        } else {
            None
        }
    });
    Ok((count, cached))
}

pub fn count_matches(
    requests: &[(SessionId, Source)],
    query: &str,
    jobs: usize,
    cache_dir: &Path,
) -> Result<Vec<(SessionId, usize)>, String> {
    let folded_query = query.to_lowercase();
    let query_key = query_key(&folded_query);
    let signature_cache = std::sync::OnceLock::new();
    let mut count_cache = MatchCountCache::load(cache_dir);
    let mut counts = vec![None; requests.len()];
    let mut pending = Vec::with_capacity(requests.len());
    for (index, (session, source)) in requests.iter().enumerate() {
        let file = match source {
            Source::Codex(path) | Source::Claude(path) => Some(path),
            Source::Devin { .. } => None,
        };
        let identity = file.and_then(|path| {
            let fingerprint = FileFingerprint::at(path)?;
            Some((path_key(path), fingerprint))
        });
        let exact = identity.and_then(|(path_key, fingerprint)| {
            let cached = count_cache.entries.get(&(path_key, query_key))?;
            (cached.fingerprint == fingerprint).then_some(cached.count)
        });
        if let Some(count) = exact {
            counts[index] = Some(count);
        } else {
            pending.push((index, *session, source, identity));
        }
    }
    let mut changed = false;
    let mut results = Vec::new();
    if !pending.is_empty() {
        let jobs = jobs.clamp(1, 32).min(pending.len());
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(jobs)
            .build()
            .map_err(|error| error.to_string())?;
        results = pool.install(|| {
            pending
                .par_iter()
                .map(|(index, session, source, identity)| {
                    let cached = identity.and_then(|(path_key, fingerprint)| {
                        let cache =
                            signature_cache.get_or_init(|| MatchSignatureCache::load(cache_dir));
                        let cached = cache.entries.get(&path_key)?;
                        (cached.fingerprint == fingerprint).then_some(cached)
                    });
                    if let Some(cached) = cached
                        && !cached.signature.may_contain(&folded_query)
                    {
                        return Ok((*index, *session, 0, None, *identity));
                    }
                    if let Some((path_key, fingerprint)) = identity
                        && let Some(cached) = read_document_cache_any(cache_dir, *path_key)
                    {
                        if cached.fingerprint == *fingerprint {
                            return Ok((
                                *index,
                                *session,
                                cached.document.count(&folded_query),
                                None,
                                *identity,
                            ));
                        }
                        let source_path = match *source {
                            Source::Codex(path) | Source::Claude(path) => Some(path),
                            Source::Devin { .. } => None,
                        };
                        if !folded_query.is_empty()
                            && let Some(path) = source_path
                            && let Some((document, content_hash)) =
                                append_document(source, path, cached, *fingerprint)
                            && FileFingerprint::at(path) == Some(*fingerprint)
                        {
                            write_document_cache(
                                cache_dir,
                                *path_key,
                                *fingerprint,
                                content_hash,
                                &document,
                            );
                            return Ok((
                                *index,
                                *session,
                                document.count(&folded_query),
                                None,
                                *identity,
                            ));
                        }
                    }
                    count_source(source, &folded_query, cache_dir)
                        .map(|(count, signature)| (*index, *session, count, signature, None))
                })
                .collect()
        });
    }
    let has_new_signatures = results.iter().any(|result| {
        result
            .as_ref()
            .is_ok_and(|(_, _, _, cached, _)| cached.is_some())
    });
    let mut cache = match signature_cache.into_inner() {
        Some(cache) => cache,
        None if has_new_signatures => MatchSignatureCache::load(cache_dir),
        None => MatchSignatureCache::default(),
    };
    let mut count_changed = false;
    for result in results {
        let (index, _, count, signature, count_identity) = result?;
        counts[index] = Some(count);
        if let Some((path_key, fingerprint)) = count_identity {
            count_cache
                .entries
                .insert((path_key, query_key), CachedCount { fingerprint, count });
            count_changed = true;
        }
        if let Some((path, signature)) = signature {
            let path_key = path_key(&path);
            count_cache.entries.insert(
                (path_key, query_key),
                CachedCount {
                    fingerprint: signature.fingerprint,
                    count,
                },
            );
            cache.entries.insert(path_key, signature);
            changed = true;
            count_changed = true;
        }
    }
    if changed {
        cache.prune();
        cache.save(cache_dir);
        prune_text_cache(cache_dir);
    }
    if count_changed {
        count_cache.prune();
        count_cache.save(cache_dir);
    }
    Ok(requests
        .iter()
        .enumerate()
        .map(|(index, (session, _))| (*session, counts[index].unwrap_or(0)))
        .collect())
}

fn retitle(mut doc: Doc, found: &Found) -> Doc {
    doc.title_folded = found.title.to_ascii_lowercase();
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
        title_folded: found.title.to_ascii_lowercase(),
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
            doc
        }
        Source::Codex(path) | Source::Claude(path) => {
            let Some(fingerprint) = FileFingerprint::at(path) else {
                return empty_doc(found, Revision::Missing);
            };
            let mut doc = empty_doc(found, Revision::Missing);
            match read_from(path, 0, fingerprint.len) {
                Some(bytes) => {
                    stats.bytes_read += bytes.len() as u64;
                    let (committed, pending, consumed) = index_lines(&found.source, &bytes);
                    doc.committed = committed;
                    doc.pending = pending;
                    let offset = consumed as u64;
                    doc.revision = Revision::File {
                        fingerprint,
                        offset,
                        head: window_hash(&bytes[..consumed], 0, offset.min(CHECK_WINDOW)),
                        boundary: window_hash(
                            &bytes[..consumed],
                            offset.saturating_sub(CHECK_WINDOW),
                            offset,
                        ),
                    };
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
    next.committed.extend(committed);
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

fn read_from(path: &Path, start: u64, end: u64) -> Option<Vec<u8>> {
    let mut file = std::fs::File::open(path).ok()?;
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::with_capacity(end.saturating_sub(start) as usize);
    file.take(end.saturating_sub(start))
        .read_to_end(&mut bytes)
        .ok()?;
    Some(bytes)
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

fn line_events(source: &Source, line: &[u8]) -> Vec<AgentEvent> {
    if line.is_empty() || line.len() > MAX_HISTORY_LINE_BYTES {
        return Vec::new();
    }
    let markers: &[&str] = match source {
        Source::Codex(_) => &["\"response_item\""],
        Source::Claude(_) => &["\"user\"", "\"assistant\""],
        Source::Devin { .. } => return Vec::new(),
    };
    let Ok(line) = std::str::from_utf8(line) else {
        return Vec::new();
    };
    if !markers.iter().any(|marker| line.contains(marker)) {
        return Vec::new();
    }
    let builder = match source {
        Source::Codex(_) => {
            let Ok(entry): Result<codex::Record, _> = serde_json::from_str(line) else {
                return Vec::new();
            };
            codex::build(std::iter::once(entry))
        }
        Source::Claude(_) => {
            let Ok(entry): Result<claude::Record, _> = serde_json::from_str(line) else {
                return Vec::new();
            };
            claude::build(std::iter::once(entry))
        }
        Source::Devin { .. } => return Vec::new(),
    };
    builder.finish()
}

fn index_line(source: &Source, line: &[u8], out: &mut Text) {
    push_events(out, &line_events(source, line));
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
    Ascii(Box<memchr::memmem::Finder<'static>>),
    Unicode(String),
}

impl Matcher {
    fn new(query: &str) -> Self {
        if query.is_ascii() {
            Self::Ascii(Box::new(
                memchr::memmem::Finder::new(query.to_ascii_lowercase().as_bytes()).into_owned(),
            ))
        } else {
            Self::Unicode(query.to_lowercase())
        }
    }

    fn hit(&self, doc: &Doc) -> Option<SearchHit> {
        let (title_match, snippet) = match self {
            Self::Ascii(finder) => {
                let title_match = finder.find(doc.title_folded.as_bytes()).is_some();
                let snippet = [&doc.committed, &doc.pending].into_iter().find_map(|text| {
                    finder
                        .find(text.folded.as_bytes())
                        .map(|at| snippet(&text.original, at, finder.needle().len()))
                });
                (title_match, snippet)
            }
            Self::Unicode(query) => {
                let title_match = doc.title.to_lowercase().contains(query.as_str());
                let snippet = [&doc.committed, &doc.pending].into_iter().find_map(|text| {
                    let lowered = text.original.to_lowercase();
                    lowered
                        .find(query.as_str())
                        .map(|at| snippet(&lowered, at, query.len()))
                });
                (title_match, snippet)
            }
        };
        (title_match || snippet.is_some()).then(|| SearchHit {
            session: doc.session,
            title: doc.title.clone(),
            updated_at: doc.updated_at,
            title_match,
            snippet,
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

    fn assert_matches_uncached(index: &SearchIndex, found: &[Found], queries: &[&str]) {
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
    fn compressed_search_documents_roundtrip_and_count_exactly() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.jsonl");
        std::fs::write(&source, "x").unwrap();
        let fingerprint = FileFingerprint::at(&source).unwrap();
        let key = path_key(&source);
        let mut document = SearchDocument::default();
        document.add(
            "ASCII retry backoff
",
        );
        document.add(
            "unicode école ÉCOLE
",
        );
        document.add(
            "no match here
",
        );
        write_document_cache(dir.path(), key, fingerprint, [7; 32], &document);
        let loaded = read_document_cache(dir.path(), key, fingerprint).unwrap();
        for query in [
            "retry", "ÉCOLE", "missing", "", "backoff
",
        ] {
            let folded = query.to_lowercase();
            let expected = [
                "ASCII retry backoff
",
                "unicode école ÉCOLE
",
                "no match here
",
            ]
            .iter()
            .filter(|text| text.to_lowercase().contains(&folded))
            .count();
            assert_eq!(loaded.count(&folded), expected, "{query:?}");
        }
    }

    #[test]
    fn persistent_match_counts_are_exact_across_repeated_queries() {
        let fixture = fixture(2);
        let cache = fixture._dir.path().join("count-cache");
        let requests: Vec<_> = fixture
            .found
            .iter()
            .take(4)
            .enumerate()
            .map(|(index, item)| (SessionId::from_u128(index as u128 + 1), item.source.clone()))
            .collect();
        for query in ["retry loop 0", "nothing like this", "BASH  cargo build"] {
            for _ in 0..2 {
                let counts = count_matches(&requests, query, 4, &cache).unwrap();
                assert_eq!(counts.len(), requests.len());
                for (session, count) in counts {
                    let source = &requests[usize::try_from(session.0.as_u128()).unwrap() - 1].1;
                    let expected = load(source)
                        .unwrap()
                        .iter()
                        .filter(|event| event.matches_search(query))
                        .count();
                    assert_eq!(count, expected, "query {query:?}");
                }
            }
        }
    }

    #[test]
    fn persistent_match_counts_invalidate_appended_files() {
        let fixture = fixture(1);
        let cache = fixture._dir.path().join("count-cache");
        let requests = vec![
            (SessionId::from_u128(1), fixture.found[0].source.clone()),
            (SessionId::from_u128(2), fixture.found[1].source.clone()),
        ];
        let counts = count_matches(&requests, "brand new needle", 2, &cache).unwrap();
        assert_eq!(
            counts,
            vec![(SessionId::from_u128(1), 0), (SessionId::from_u128(2), 0)]
        );
        append_to(&fixture.paths[0], &codex_line("user", "brand new needle"));
        append_to(&fixture.paths[1], &claude_line("Another brand new needle"));
        for query in ["brand new needle", "retry loop", "BASH  cargo build"] {
            let counts = count_matches(&requests, query, 2, &cache).unwrap();
            for (session, count) in counts {
                let source = &requests[usize::try_from(session.0.as_u128()).unwrap() - 1].1;
                let expected = load(source)
                    .unwrap()
                    .iter()
                    .filter(|event| event.matches_search(query))
                    .count();
                assert_eq!(count, expected, "query {query:?}");
            }
        }
    }

    #[test]
    fn compressed_search_documents_extend_appended_files_exactly() {
        let fixture = fixture(1);
        let cache = fixture._dir.path().join("count-cache");
        for (path, source, appended) in [
            (
                &fixture.paths[0],
                &fixture.found[0].source,
                codex_line("user", "an appended exact needle"),
            ),
            (
                &fixture.paths[1],
                &fixture.found[1].source,
                claude_line("an appended exact needle"),
            ),
        ] {
            let before = FileFingerprint::at(path).unwrap();
            count_source(source, "needle", &cache).unwrap();
            let cached = read_document_cache_any(&cache, path_key(path)).unwrap();
            append_to(path, &appended);
            let current = FileFingerprint::at(path).unwrap();
            let (document, content_hash) = append_document(source, path, cached, current).unwrap();
            write_document_cache(&cache, path_key(path), current, content_hash, &document);
            append_to(path, &appended);
            let second_current = FileFingerprint::at(path).unwrap();
            let second_cached = read_document_cache_any(&cache, path_key(path)).unwrap();
            let (document, _) =
                append_document(source, path, second_cached, second_current).unwrap();
            let events = load(source).unwrap();
            let mut expected = SearchDocument::default();
            for event in &events {
                expected.add_event(event);
            }
            let nonzero = |document: &SearchDocument| {
                document
                    .lengths
                    .iter()
                    .filter(|length| **length != 0)
                    .copied()
                    .collect::<Vec<_>>()
            };
            assert_eq!(nonzero(&document), nonzero(&expected));
            assert_eq!(document.text, expected.text);
            assert_eq!(
                document.count("exact needle"),
                expected.count("exact needle")
            );
            assert!(before.len < current.len);
        }
    }

    #[test]
    fn compressed_search_documents_continue_adjacent_assistant_text() {
        let fixture = fixture(1);
        let cache = fixture._dir.path().join("count-cache");
        let path = &fixture.paths[0];
        let source = &fixture.found[0].source;
        count_source(source, "needle", &cache).unwrap();
        let cached = read_document_cache_any(&cache, path_key(path)).unwrap();
        append_to(path, &codex_line("assistant", "second exact needle"));
        let current = FileFingerprint::at(path).unwrap();
        let (document, _) = append_document(source, path, cached, current).unwrap();
        let events = load(source).unwrap();
        let mut expected = SearchDocument::default();
        for event in &events {
            expected.add_event(event);
        }
        let nonzero = |document: &SearchDocument| {
            document
                .lengths
                .iter()
                .filter(|length| **length != 0)
                .copied()
                .collect::<Vec<_>>()
        };
        assert_eq!(nonzero(&document), nonzero(&expected));
        assert_eq!(document.text, expected.text);
        assert!(document.count("\n\nsecond exact needle") > 0);
    }

    #[test]
    fn compressed_search_documents_rebuild_after_truncated_histories() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout-long.jsonl");
        let mut text = String::from("{\"type\":\"session_meta\",\"payload\":{\"id\":\"x\"}}\n");
        for index in 0..650 {
            text.push_str(&codex_line("user", &format!("question {index}")));
            text.push_str(&codex_line("assistant", &format!("answer {index}")));
        }
        std::fs::write(&path, text).unwrap();
        let source = Source::Codex(path.clone());
        let cache = dir.path().join("cache");
        count_source(&source, "answer", &cache).unwrap();
        let cached = read_document_cache_any(&cache, path_key(&path)).unwrap();
        append_to(&path, &codex_line("assistant", "appended answer"));
        let current = FileFingerprint::at(&path).unwrap();
        assert!(append_document(&source, &path, cached, current).is_none());
    }

    #[test]
    fn compressed_search_documents_reject_rewritten_prefixes() {
        let fixture = fixture(1);
        let cache = fixture._dir.path().join("count-cache");
        let path = &fixture.paths[0];
        let source = &fixture.found[0].source;
        count_source(source, "needle", &cache).unwrap();
        let cached = read_document_cache_any(&cache, path_key(path)).unwrap();
        let mut bytes = std::fs::read(path).unwrap();
        let position = bytes.iter().position(|byte| *byte == b'x').unwrap();
        bytes[position] = b'y';
        bytes.extend_from_slice(codex_line("user", "an appended needle").as_bytes());
        std::fs::write(path, bytes).unwrap();
        let current = FileFingerprint::at(path).unwrap();
        assert!(append_document(source, path, cached, current).is_none());
    }

    #[test]
    fn negative_signatures_never_exclude_exact_matches() {
        let samples = [
            "plain ASCII retry loop",
            "unicode école ÉCOLE ",
            "symbols no-such-text-in-any-transcript",
            "newlines\nand\ttabs",
        ];
        let queries = ["retry", "missing", "ÉCOLE", "", "no-such", "\n"];
        for sample in samples {
            let folded = sample.to_lowercase();
            let mut signature = Signature::default();
            signature.add(&folded);
            for query in queries {
                let query = query.to_lowercase();
                if !signature.may_contain(&query) {
                    assert!(!folded.contains(&query), "{sample:?} vs {query:?}");
                }
            }
        }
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
    fn unchanged_files_are_not_read_again() {
        let fixture = fixture(4);
        let mut index = SearchIndex::new();
        index.refresh(&fixture.found);
        let stats = index.refresh(&fixture.found);
        assert_eq!(stats.unchanged, 8);
        assert_eq!(stats.bytes_read, 0);
        assert_matches_uncached(&index, &fixture.found, &["retry", "answer 2", "chat"]);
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
            &index,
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
        assert_matches_uncached(&index, &found, &["streamed half", "retry"]);
        append_to(path, second.trim_end_matches('\n'));
        let found = refound(&fixture.found);
        let stats = index.refresh(&found);
        assert_eq!(stats.appended, 1);
        assert_eq!(index.search("streamed half", 10).len(), 1);
        assert_matches_uncached(&index, &found, &["streamed half", "retry"]);
        append_to(
            path,
            &format!("\n{}", codex_line("user", "after the newline")),
        );
        let found = refound(&fixture.found);
        index.refresh(&found);
        assert_eq!(index.search("after the newline", 10).len(), 1);
        assert_matches_uncached(&index, &found, &["streamed half", "after the newline"]);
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
        assert_matches_uncached(&index, &found, &["rewritten", "short", "retry", "answer"]);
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
            &index,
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
        assert_matches_uncached(&index, &found, &["retry", "chat"]);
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
        assert_matches_uncached(&index, &second, &["draft", "plan"]);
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

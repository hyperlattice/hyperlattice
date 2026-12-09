use super::{FileFingerprint, Found, MAX_HISTORY_LINE_BYTES, Source, claude, codex, cursor, devin};
use chrono::{DateTime, Utc};
use hl_core::{AgentEvent, HistorySearchHit, SessionId, ToolContent};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hasher};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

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
        prefix_hash: u64,
    },
    Activity(DateTime<Utc>),
    Missing,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Text {
    original: String,
    folded: String,
    non_ascii: bool,
}

impl Text {
    fn push(&mut self, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        self.original.push_str(text);
        self.original.push('\n');
        if text.is_ascii() {
            let start = self.folded.len();
            self.folded.push_str(text);
            self.folded.push('\n');
            self.folded[start..].make_ascii_lowercase();
        } else {
            self.non_ascii = true;
            hl_core::push_search_folded(&mut self.folded, text);
            self.folded.push('\n');
        }
    }

    fn extend(&mut self, other: Text) {
        if self.original.is_empty() {
            *self = other;
        } else {
            self.original.push_str(&other.original);
            self.folded.push_str(&other.folded);
            self.non_ascii |= other.non_ascii;
        }
    }

    fn snippet(&self, at: usize, len: usize) -> String {
        if !self.non_ascii {
            return snippet(&self.original, at, len);
        }
        let folded_bytes = self.folded.as_bytes();
        let start_line = memchr::memchr_iter(b'\n', &folded_bytes[..at]).count();
        let extra_lines = memchr::memchr_iter(b'\n', &folded_bytes[at..at + len]).count();
        let end_line = start_line + extra_lines;
        let folded_line_start =
            memchr::memrchr(b'\n', &folded_bytes[..at]).map_or(0, |index| index + 1);
        let (orig_line_start, orig_line_end) =
            line_byte_range(&self.original, start_line, end_line);
        let orig_slice = &self.original[orig_line_start..orig_line_end];
        let rel_at = at - folded_line_start;
        if let Some((orig_start, orig_end)) =
            hl_core::map_folded_span(orig_slice, rel_at, rel_at + len)
        {
            snippet(orig_slice, orig_start, orig_end - orig_start)
        } else {
            snippet(&self.folded, at, len)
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
        let Some(matcher) = Matcher::new(query) else {
            return Vec::new();
        };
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

fn retitle(mut doc: Doc, found: &Found) -> Doc {
    doc.title_folded = hl_core::fold_search_text(&found.title);
    doc.title = found.title.clone();
    doc.updated_at = found.updated_at;
    doc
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
        title_folded: hl_core::fold_search_text(&found.title),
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
            let mut doc = empty_doc(found, Revision::Missing);
            match read_from(path, 0, fingerprint.len) {
                Some(bytes) => {
                    stats.bytes_read += bytes.len() as u64;
                    let (committed, pending, consumed) = index_lines(&found.source, &bytes);
                    doc.committed = committed;
                    doc.pending = pending;
                    doc.committed.compact();
                    doc.pending.compact();
                    let offset = consumed as u64;
                    doc.revision = Revision::File {
                        fingerprint,
                        offset,
                        prefix_hash: hash_parts(&[&bytes[..consumed]]),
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
        prefix_hash,
        ..
    } = doc.revision
    else {
        return None;
    };
    if fingerprint.len < offset {
        return None;
    }
    // A rewrite can leave the first and last few kilobytes unchanged, so the
    // whole committed prefix must be validated before its indexed text is reused.
    let prefix = read_from(path, 0, offset)?;
    stats.bytes_read += prefix.len() as u64;
    if hash_parts(&[&prefix]) != prefix_hash {
        return None;
    }
    let tail = read_from(path, offset, fingerprint.len)?;
    stats.bytes_read += tail.len() as u64;
    let (committed, pending, consumed) = index_lines(&found.source, &tail);
    let mut next = retitle(doc.clone(), found);
    next.committed.extend(committed);
    next.pending = pending;
    let new_offset = offset + consumed as u64;
    next.revision = Revision::File {
        fingerprint,
        offset: new_offset,
        prefix_hash: hash_parts(&[&prefix, &tail[..consumed]]),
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

fn hash_parts(parts: &[&[u8]]) -> u64 {
    let mut hasher = DefaultHasher::new();
    let mut len = 0u64;
    for part in parts {
        hasher.write(part);
        len += part.len() as u64;
    }
    hasher.write_u64(len);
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
        Source::Devin { .. } | Source::Cursor { .. } => return,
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
            let Ok(entry): Result<claude::Record, _> = serde_json::from_str(line) else {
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

struct Matcher {
    finder: Box<memchr::memmem::Finder<'static>>,
}

impl Matcher {
    fn new(query: &str) -> Option<Self> {
        let folded = hl_core::fold_search_text(query);
        if folded.is_empty() {
            return None;
        }
        Some(Self {
            finder: Box::new(memchr::memmem::Finder::new(folded.as_bytes()).into_owned()),
        })
    }

    fn hit(&self, doc: &Doc) -> Option<SearchHit> {
        let title_match = self.finder.find(doc.title_folded.as_bytes()).is_some();
        let snippet = [&doc.committed, &doc.pending].into_iter().find_map(|text| {
            self.finder
                .find(text.folded.as_bytes())
                .map(|at| text.snippet(at, self.finder.needle().len()))
        });
        (title_match || snippet.is_some()).then(|| SearchHit {
            session: doc.session,
            title: doc.title.clone(),
            updated_at: doc.updated_at,
            title_match,
            snippet,
        })
    }
}

fn line_byte_range(text: &str, start_line: usize, end_line: usize) -> (usize, usize) {
    let bytes = text.as_bytes();
    let mut newlines = memchr::memchr_iter(b'\n', bytes);
    let start = if start_line == 0 {
        0
    } else {
        newlines
            .nth(start_line - 1)
            .map_or(text.len(), |index| index + 1)
    };
    let end = newlines.nth(end_line - start_line).unwrap_or(text.len());
    (start, end)
}

fn snippet(text: &str, at: usize, len: usize) -> String {
    let line_start = memchr::memrchr(b'\n', &text.as_bytes()[..at]).map_or(0, |index| index + 1);
    let line_end = memchr::memchr(b'\n', &text.as_bytes()[at + len..])
        .map_or(text.len(), |index| at + len + index);
    let mut start = at.saturating_sub(SNIPPET_CONTEXT).max(line_start);
    while !text.is_char_boundary(start) {
        start -= 1;
    }
    while start > line_start
        && text[start..]
            .chars()
            .next()
            .is_some_and(hl_core::is_combining_mark)
    {
        start -= 1;
        while !text.is_char_boundary(start) {
            start -= 1;
        }
    }
    let mut end = (at + len + SNIPPET_CONTEXT).min(line_end);
    while !text.is_char_boundary(end) {
        end += 1;
    }
    while end < line_end
        && let Some(ch) = text[end..].chars().next()
        && hl_core::is_combining_mark(ch)
    {
        end += ch.len_utf8();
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
            &index,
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
        assert_eq!(hits[1].snippet.as_deref(), Some("Überprüfe den Café"));
        assert_eq!(index.search("CAFÉ", 1).len(), 1);
    }

    #[test]
    fn accent_insensitive_queries_match_composed_and_decomposed_unicode() {
        let dir = tempfile::tempdir().unwrap();
        let composed = dir.path().join("composed.jsonl");
        let decomposed = dir.path().join("decomposed.jsonl");
        let resume = dir.path().join("resume.jsonl");
        std::fs::write(&composed, codex_line("user", "Meet at the Café downtown")).unwrap();
        std::fs::write(
            &decomposed,
            codex_line("user", "Meet at the Cafe\u{0301} uptown"),
        )
        .unwrap();
        std::fs::write(&resume, codex_line("assistant", "Updated my résumé draft")).unwrap();
        let list = vec![
            found(Source::Codex(composed), "c", "Café Notes"),
            found(Source::Codex(decomposed), "d", "Uptown"),
            found(Source::Codex(resume), "r", "Re\u{0301}sume\u{0301} review"),
        ];
        let mut index = SearchIndex::new();
        index.refresh(&list);

        for query in ["cafe", "café", "CAFÉ", "cafe\u{0301}"] {
            let hits = index.search(query, 10);
            assert_eq!(hits.len(), 2, "query {query:?}");
            assert!(hits[0].title_match);
            assert_eq!(hits[0].title, "Café Notes");
            assert_eq!(
                hits[0].snippet.as_deref(),
                Some("Meet at the Café downtown")
            );
            assert_eq!(
                hits[1].snippet.as_deref(),
                Some("Meet at the Cafe\u{0301} uptown")
            );
        }

        for query in ["resume", "résumé", "RÉSUMÉ", "re\u{0301}sume\u{0301}"] {
            let hits = index.search(query, 10);
            assert_eq!(hits.len(), 1, "query {query:?}");
            assert!(hits[0].title_match);
            assert_eq!(hits[0].snippet.as_deref(), Some("Updated my résumé draft"));
        }

        assert!(index.search("\u{0301}", 10).is_empty());
        assert_matches_uncached(
            &index,
            &list,
            &["cafe", "café", "resume", "re\u{0301}sume\u{0301}"],
        );
    }

    #[test]
    fn non_ascii_snippets_keep_exact_line_and_combining_marks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("multiline.jsonl");
        let pad = "a".repeat(60);
        let text = format!("First line Café\\n{pad} Cafe\u{0301} {pad}");
        std::fs::write(&path, codex_line("user", &text)).unwrap();
        let list = vec![found(Source::Codex(path), "m", "Multi")];
        let mut index = SearchIndex::new();
        index.refresh(&list);

        let hits = index.search("cafe", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].snippet.as_deref(), Some("First line Café"));

        let second_line_hits = index.search("aaaa cafe", 10);
        assert_eq!(second_line_hits.len(), 1);
        let snippet = second_line_hits[0].snippet.as_deref().unwrap();
        assert!(snippet.contains("Cafe\u{0301}"), "snippet was {snippet:?}");
        assert!(snippet.starts_with('…') && snippet.ends_with('…'));
    }
}

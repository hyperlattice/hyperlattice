use super::{FileFingerprint, Source, emit_event_search_text, event_search_text, load};
use chrono::{DateTime, Utc};
use hl_core::{AgentEvent, SessionId};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::thread;

const VERSION: u32 = 8;
const QUERY_CACHE_LIMIT: usize = 8;
const BLOOM_BYTES: usize = 2 * 1024;
const BLOOM_BITS: usize = BLOOM_BYTES * 8;
const BLOOM_HASHES: u64 = 2;
const ASCII_LOWER: [u8; 256] = ascii_lower_table();

const fn ascii_lower_table() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut index = 0;
    while index < 256 {
        table[index] = (index as u8).to_ascii_lowercase();
        index += 1;
    }
    table
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RefreshStats {
    pub unchanged: usize,
    pub rebuilt: usize,
    pub removed: usize,
}

#[derive(Default)]
pub struct RecentIndex {
    entries: HashMap<SessionId, Entry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Entry {
    source: Source,
    revision: Revision,
    bloom: Option<Vec<u64>>,
    queries: Vec<(String, usize)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Revision {
    File {
        len: u64,
        modified_secs: i64,
        modified_nanos: u32,
    },
    Activity {
        secs: i64,
        nanos: u32,
    },
    Missing,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    version: u32,
    entries: Vec<(SessionId, Entry)>,
}

impl RecentIndex {
    pub fn load(path: &Path) -> Self {
        let Ok(bytes) = std::fs::read(path) else {
            return Self::default();
        };
        let Ok(stored) = bincode::deserialize::<Stored>(&bytes) else {
            return Self::default();
        };
        if stored.version != VERSION {
            return Self::default();
        }
        let entries = stored.entries.into_iter().collect();
        Self { entries }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let Some(parent) = path.parent() else {
            return Ok(());
        };
        std::fs::create_dir_all(parent)?;
        let mut entries: Vec<_> = self
            .entries
            .iter()
            .map(|(id, entry)| (*id, entry.clone()))
            .collect();
        entries.sort_by_key(|(id, _)| *id);
        let stored = Stored {
            version: VERSION,
            entries,
        };
        let bytes = bincode::serialize(&stored).map_err(std::io::Error::other)?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        use std::io::Write as _;
        temporary.write_all(&bytes)?;
        temporary.as_file().sync_all()?;
        temporary
            .persist(path)
            .map_err(|error| error.error)
            .map(|_| ())
    }

    pub fn refresh(
        &mut self,
        found: &[(SessionId, Source, DateTime<Utc>, Option<u64>)],
    ) -> RefreshStats {
        let mut seen = HashSet::with_capacity(found.len());
        let mut unique = Vec::new();
        for (session, source, updated_at, len) in found {
            if seen.insert(*session) {
                unique.push((*session, source, *updated_at, *len));
            }
        }
        let before = self.entries.len();
        self.entries.retain(|session, _| seen.contains(session));
        let removed = before - self.entries.len();
        let mut rebuild = Vec::new();
        for item in unique {
            let revision = Revision::current(item.1, item.2, item.3);
            if self
                .entries
                .get(&item.0)
                .is_none_or(|entry| entry.source != *item.1 || entry.revision != revision)
            {
                rebuild.push(item);
            }
        }
        let rebuilt_count = rebuild.len();
        let rebuilt: Vec<(SessionId, Entry)> = if rebuild.is_empty() {
            Vec::new()
        } else {
            rebuild
                .par_iter()
                .with_min_len(4)
                .map(|item| (item.0, build_entry(item.1, item.2, item.3)))
                .collect()
        };
        for (session, entry) in rebuilt {
            self.entries.insert(session, entry);
        }
        RefreshStats {
            unchanged: self.entries.len() - rebuilt_count,
            rebuilt: rebuilt_count,
            removed,
        }
    }

    pub fn candidates(&self, query: &str) -> HashSet<SessionId> {
        let folded = query.to_lowercase();
        if folded.len() < 3 {
            return self.entries.keys().copied().collect();
        }
        let bytes = folded.as_bytes();
        self.entries
            .iter()
            .filter_map(|(session, entry)| {
                let matches = entry
                    .bloom
                    .as_ref()
                    .is_none_or(|bits| bytes.windows(3).all(|gram| bloom_contains(bits, gram)));
                matches.then_some(*session)
            })
            .collect()
    }

    pub fn count_matches(
        &mut self,
        query: &str,
        candidates: &HashSet<SessionId>,
        jobs: usize,
    ) -> Result<(Vec<(SessionId, usize)>, bool), String> {
        let folded = query.to_lowercase();
        let mut counts = Vec::new();
        let mut missing = Vec::new();
        let mut ordered: Vec<_> = candidates.iter().copied().collect();
        ordered.sort_unstable();
        for session in ordered {
            let Some(entry) = self.entries.get(&session) else {
                continue;
            };
            if let Some((_, count)) = entry.queries.iter().find(|(cached, _)| cached == &folded) {
                if *count > 0 {
                    counts.push((session, *count));
                }
            } else {
                missing.push((session, entry.source.clone()));
            }
        }
        let jobs = jobs.clamp(1, 32);
        let computed = parallel_map(&missing, jobs, |(session, source)| {
            (*session, count_source_matches(source, &folded))
        });
        let mut updated = false;
        for (session, result) in computed {
            let count = result.map_err(|error| format!("{session}: {error}"))?;
            if let Some(entry) = self.entries.get_mut(&session) {
                if entry.queries.len() >= QUERY_CACHE_LIMIT {
                    entry.queries.remove(0);
                }
                entry.queries.push((folded.clone(), count));
                updated = true;
            }
            if count > 0 {
                counts.push((session, count));
            }
        }
        counts.sort_unstable();
        Ok((counts, updated))
    }
}

fn parallel_map<T, U>(items: &[T], jobs: usize, map: impl Fn(&T) -> U + Sync) -> Vec<U>
where
    T: Sync,
    U: Send,
{
    if items.len() < 2 || jobs == 1 {
        return items.iter().map(map).collect();
    }
    let threads = jobs.min(items.len());
    let chunk_size = items.len().div_ceil(threads);
    thread::scope(|scope| {
        let workers: Vec<_> = items
            .chunks(chunk_size)
            .map(|chunk| {
                let map = &map;
                scope.spawn(move || chunk.iter().map(map).collect::<Vec<_>>())
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap())
            .collect()
    })
}

pub fn count_events(events: &[AgentEvent], query: &str) -> usize {
    let mut text = String::new();
    events
        .iter()
        .filter(|event| {
            text.clear();
            emit_event_search_text(event, &mut |part| text.push_str(part));
            if text.is_ascii() {
                text.make_ascii_lowercase();
                text.contains(query)
            } else {
                text.to_lowercase().contains(query)
            }
        })
        .count()
}

fn count_source_matches(source: &Source, query: &str) -> Result<usize, String> {
    let events = load(source)?;
    Ok(count_events(&events, query))
}

impl Revision {
    fn current(source: &Source, updated_at: DateTime<Utc>, len: Option<u64>) -> Self {
        match source {
            Source::Codex(path) | Source::Claude(path) => len.map_or_else(
                || {
                    FileFingerprint::at(path).map_or(Self::Missing, |fingerprint| Self::File {
                        len: fingerprint.len,
                        modified_secs: fingerprint.modified_secs,
                        modified_nanos: fingerprint.modified_nanos,
                    })
                },
                |len| Self::File {
                    len,
                    modified_secs: updated_at.timestamp(),
                    modified_nanos: updated_at.timestamp_subsec_nanos(),
                },
            ),
            Source::Devin { .. } => Self::Activity {
                secs: updated_at.timestamp(),
                nanos: updated_at.timestamp_subsec_nanos(),
            },
        }
    }
}

struct BloomWriter {
    bits: Vec<u64>,
    len: usize,
    first: u64,
}

impl BloomWriter {
    fn new() -> Self {
        Self {
            bits: vec![0u64; BLOOM_BYTES / 8],
            len: 0,
            first: 0,
        }
    }

    fn reset_event(&mut self) {
        self.len = 0;
        self.first = 0;
    }

    fn push_text(&mut self, text: &str) {
        if text.is_ascii() {
            for byte in text.bytes() {
                self.push_byte(ASCII_LOWER[byte as usize]);
            }
        }
    }

    fn push_byte(&mut self, byte: u8) {
        if self.len < 3 {
            self.first |= u64::from(byte) << (self.len * 8);
            self.len += 1;
        } else {
            self.first = (self.first >> 8) | (u64::from(byte) << 16);
        }
        if self.len >= 3 {
            let (first, step) = trigram_positions(self.first);
            insert_positions(&mut self.bits, first, step);
        }
    }

    fn finish(self) -> Vec<u64> {
        self.bits
    }
}

fn build_entry(source: &Source, updated_at: DateTime<Utc>, len: Option<u64>) -> Entry {
    let revision = Revision::current(source, updated_at, len);
    let bloom = load(source).ok().map(|events| {
        let mut bloom = BloomWriter::new();
        for event in &events {
            bloom.reset_event();
            let mut non_ascii = false;
            emit_event_search_text(event, &mut |part| {
                non_ascii |= !part.is_ascii();
                bloom.push_text(part);
            });
            if non_ascii {
                let text = event_search_text(event).to_lowercase();
                for gram in text.as_bytes().windows(3) {
                    bloom_insert(&mut bloom.bits, gram);
                }
            }
        }
        bloom.finish()
    });
    Entry {
        source: source.clone(),
        revision,
        bloom,
        queries: Vec::new(),
    }
}

fn bloom_insert(bits: &mut [u64], gram: &[u8]) {
    let (first, step) = gram_positions(gram);
    insert_positions(bits, first, step);
}

fn insert_positions(bits: &mut [u64], mut position: usize, step: usize) {
    for _ in 0..BLOOM_HASHES {
        bits[position / 64] |= 1u64 << (position % 64);
        position = position.wrapping_add(step) & (BLOOM_BITS - 1);
    }
}

fn bloom_contains(bits: &[u64], gram: &[u8]) -> bool {
    let (mut position, step) = gram_positions(gram);
    for _ in 0..BLOOM_HASHES {
        if bits[position / 64] & (1u64 << (position % 64)) == 0 {
            return false;
        }
        position = position.wrapping_add(step) & (BLOOM_BITS - 1);
    }
    true
}

fn gram_positions(gram: &[u8]) -> (usize, usize) {
    let mut packed = 0;
    for (index, byte) in gram.iter().enumerate() {
        packed |= u64::from(*byte) << (index * 8);
    }
    trigram_positions(packed)
}

fn trigram_positions(packed: u64) -> (usize, usize) {
    let mixed = packed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let first = ((mixed >> 48) as usize) & (BLOOM_BITS - 1);
    let step = (((mixed >> 32) as usize) & (BLOOM_BITS - 1)) | 1;
    (first, step)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codex_message(text: &str) -> String {
        format!(
            "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"{text}\"}}]}}}}\n"
        )
    }

    #[test]
    fn rolling_hashes_match_direct_trigram_hashes() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut text = String::new();
        for _ in 0..4096 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            text.push((b' ' + (state % 95) as u8) as char);
        }
        let mut rolling = BloomWriter::new();
        rolling.push_text(&text);
        let mut direct = vec![0u64; BLOOM_BYTES / 8];
        for gram in text.to_ascii_lowercase().as_bytes().windows(3) {
            bloom_insert(&mut direct, gram);
        }
        assert_eq!(rolling.finish(), direct);
    }

    #[test]
    fn cached_candidates_are_a_superset_after_save_and_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout-test.jsonl");
        std::fs::write(&path, codex_message("a rare cache probe")).unwrap();
        let source = Source::Codex(path);
        let session = SessionId::from_u128(42);
        let updated_at = Utc::now();
        let cache = dir.path().join("index.bin");
        let mut index = RecentIndex::default();
        assert_eq!(
            index
                .refresh(&[(session, source.clone(), updated_at, None)])
                .rebuilt,
            1
        );
        assert!(index.candidates("cache probe").contains(&session));
        assert!(!index.candidates("definitely absent").contains(&session));
        index.save(&cache).unwrap();
        let mut loaded = RecentIndex::load(&cache);
        assert!(loaded.candidates("cache probe").contains(&session));
        assert_eq!(
            loaded
                .refresh(&[(session, source, updated_at, None)])
                .unchanged,
            1
        );
    }

    #[test]
    fn exact_match_counts_are_cached() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout-test.jsonl");
        std::fs::write(&path, codex_message("a rare cache probe")).unwrap();
        let session = SessionId::from_u128(42);
        let source = Source::Codex(path);
        let mut index = RecentIndex::default();
        index.refresh(&[(session, source, Utc::now(), None)]);
        let candidates = index.candidates("cache probe");
        let (counts, updated) = index.count_matches("cache probe", &candidates, 1).unwrap();
        assert_eq!(counts, vec![(session, 1)]);
        assert!(updated);
        let (counts, updated) = index.count_matches("cache probe", &candidates, 1).unwrap();
        assert_eq!(counts, vec![(session, 1)]);
        assert!(!updated);
        let absent = index.candidates("definitely absent");
        let (counts, _) = index
            .count_matches("definitely absent", &absent, 1)
            .unwrap();
        assert!(counts.is_empty());
    }
    #[test]
    fn exact_counts_use_unicode_lowercase_semantics() {
        let events = vec![
            AgentEvent::UserMessage("ΟΣ".into()),
            AgentEvent::UserMessage("ABC".into()),
        ];
        assert_eq!(count_events(&events, "ος"), 1);
        assert_eq!(count_events(&events, "abc"), 1);
    }

    #[test]
    fn unicode_lowercase_trigrams_are_indexed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("unicode-test.jsonl");
        std::fs::write(&path, codex_message("\u{212a}ab probe ΟΣ")).unwrap();
        let source = Source::Codex(path);
        let session = SessionId::from_u128(42);
        let mut index = RecentIndex::default();
        index.refresh(&[(session, source, Utc::now(), None)]);
        assert!(index.candidates("kab").contains(&session));
        assert!(index.candidates("ος").contains(&session));
    }

    #[test]
    fn changed_files_invalidate_cached_matches() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout-test.jsonl");
        std::fs::write(&path, codex_message("a rare cache probe")).unwrap();
        let session = SessionId::from_u128(42);
        let source = Source::Codex(path.clone());
        let mut index = RecentIndex::default();
        index.refresh(&[(session, source.clone(), Utc::now(), None)]);
        let candidates = index.candidates("cache probe");
        let (counts, _) = index.count_matches("cache probe", &candidates, 1).unwrap();
        assert_eq!(counts, vec![(session, 1)]);

        std::fs::write(
            &path,
            codex_message("replacement text without the old needle"),
        )
        .unwrap();
        assert_eq!(
            index
                .refresh(&[(session, source, Utc::now(), None)])
                .rebuilt,
            1
        );
        assert!(!index.candidates("cache probe").contains(&session));
    }
}

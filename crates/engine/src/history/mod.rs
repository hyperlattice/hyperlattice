mod claude;
mod codex;
mod cursor;
mod devin;
pub mod search;

use chrono::{DateTime, Utc};
use hl_core::{
    AccountId, AccountSlot, AgentEvent, ProjectId, ProviderId, SessionId, StopReason, ToolCall,
    ToolCallId, ToolContent, ToolKind, ToolStatus, ToolUpdate, append_event_search_text,
    event_matches_folded_search, event_search_text, fold_search_string, fold_search_text,
};
use rayon::prelude::*;
use serde::de::value::MapAccessDeserializer;
use serde::de::{DeserializeOwned, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread;

const PER_STORE: usize = 200;
const MAX_EVENTS: usize = 1200;
const MAX_OUTPUT: usize = 4000;
const HEADER_BYTES: u64 = 2 * 1024 * 1024;
#[cfg(not(test))]
const LOAD_TAIL_BYTES: u64 = 64 * 1024 * 1024;
#[cfg(test)]
const LOAD_TAIL_BYTES: u64 = 512 * 1024;
const LOAD_TAIL_RECORDS: usize = MAX_EVENTS + MAX_EVENTS / 2;
const MAX_HISTORY_LINE_BYTES: usize = 16 * 1024 * 1024;
#[cfg(not(test))]
const TAIL_CHUNK: usize = 256 * 1024;
#[cfg(test)]
const TAIL_CHUNK: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AccountRef {
    pub id: AccountId,
    pub provider: ProviderId,
    pub slug: String,
}

impl AccountRef {
    pub fn from_slot(slot: AccountSlot) -> Self {
        Self {
            id: slot.id(),
            provider: slot.provider(),
            slug: slot.slug().to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Found {
    pub account: AccountRef,
    pub native_id: String,
    pub title: String,
    pub cwd: PathBuf,
    pub updated_at: DateTime<Utc>,
    pub source: Source,
}

impl Found {
    pub fn session_id(&self) -> SessionId {
        session_id(&self.account.slug, &self.native_id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Source {
    Codex(PathBuf),
    Claude(PathBuf),
    Devin { db: PathBuf, id: String },
    Cursor { db: PathBuf, id: String },
}

#[derive(Clone, Debug, Default)]
pub struct Stores {
    pub codex: Vec<(AccountRef, PathBuf)>,
    pub claude: Vec<(AccountRef, PathBuf)>,
    pub devin: Option<(AccountRef, PathBuf)>,
    pub cursor: Option<(AccountRef, PathBuf)>,
}

impl Stores {
    pub fn default_devin_db() -> Option<PathBuf> {
        dirs::data_dir()
            .map(|data| data.join("devin").join("cli").join("sessions.db"))
            .filter(|path| path.is_file())
    }

    pub fn default_cursor_acp_dir() -> Option<PathBuf> {
        dirs::home_dir()
            .map(|home| home.join(".cursor").join("acp-sessions"))
            .filter(|path| path.is_dir())
    }
}

pub fn session_id(slug: &str, native: &str) -> SessionId {
    SessionId::from_u128(hash(&format!("session:{slug}:{native}")))
}

pub fn project_id(cwd: &Path) -> ProjectId {
    ProjectId::from_u128(hash(&format!("project:{}", normalize(cwd))))
}

fn normalize(path: &Path) -> String {
    #[cfg(target_os = "macos")]
    let text = {
        let disk_spelling = crate::paths::disk_spelling_path(path);
        let comparison = crate::paths::unicode_comparison_path(disk_spelling.as_ref());
        comparison.as_ref().to_string_lossy().into_owned()
    };
    #[cfg(not(target_os = "macos"))]
    let text = path.to_string_lossy().into_owned();
    let text = text.trim_end_matches(['/', '\\']);
    if cfg!(windows) {
        text.replace('/', "\\").to_lowercase()
    } else {
        text.to_owned()
    }
}

fn hash(text: &str) -> u128 {
    let digest = Sha256::digest(text.as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    u128::from_be_bytes(bytes)
}

fn parallel_filter_map<T, U>(items: &[T], filter: impl Fn(&T) -> Option<U> + Sync) -> Vec<U>
where
    T: Sync,
    U: Send,
{
    if items.len() < 8 {
        return items.iter().filter_map(filter).collect();
    }
    let threads = std::thread::available_parallelism()
        .map_or(1, |count| count.get())
        .min(8)
        .min(items.len());
    if threads == 1 {
        return items.iter().filter_map(filter).collect();
    }
    let chunk_size = items.len().div_ceil(threads);
    thread::scope(|scope| {
        let jobs: Vec<_> = items
            .chunks(chunk_size)
            .map(|chunk| {
                let filter = &filter;
                scope.spawn(move || chunk.iter().filter_map(filter).collect::<Vec<_>>())
            })
            .collect();
        jobs.into_iter()
            .flat_map(|job| job.join().unwrap())
            .collect()
    })
}

fn scan_cache_read(cache: &Path) -> Option<Vec<Found>> {
    std::fs::read_to_string(cache)
        .ok()
        .and_then(|text| serde_json::from_str::<Vec<Found>>(&text).ok())
}

pub(crate) fn scan_cache_lookup(
    stores: &Stores,
    cache_dir: &Path,
) -> (PathBuf, Option<Vec<Found>>) {
    let key = scan_key(stores);
    let cache = cache_dir.join(format!("{key}.json"));
    let found = scan_cache_read(&cache);
    (cache, found)
}

pub(crate) fn scan_cached_with_path(
    stores: &Stores,
    cache_dir: &Path,
    cache: PathBuf,
) -> Vec<Found> {
    if let Some(found) = scan_cache_read(&cache) {
        return found;
    }

    let headers = HeaderScanCache::load(cache_dir);
    let found = scan_with_cache(stores, Some(&headers));
    if std::fs::create_dir_all(cache_dir).is_ok() {
        headers.save(cache_dir);
        if !found.is_empty()
            && let Ok(mut temporary) = tempfile::NamedTempFile::new_in(cache_dir)
        {
            let mut writer = BufWriter::new(&mut temporary);
            if serde_json::to_writer(&mut writer, &found).is_ok()
                && std::io::Write::flush(&mut writer).is_ok()
            {
                drop(writer);
                let _ = temporary.persist(&cache);
            }
        }
    }
    prune_scan_cache(cache_dir);
    found
}

pub fn scan_cached(stores: &Stores, cache_dir: &Path) -> Vec<Found> {
    let (cache, found) = scan_cache_lookup(stores, cache_dir);
    if let Some(found) = found {
        return found;
    }
    scan_cached_with_path(stores, cache_dir, cache)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct FileFingerprint {
    len: u64,
    modified_secs: i64,
    modified_nanos: u32,
}

impl FileFingerprint {
    fn at(path: &Path) -> Option<Self> {
        let metadata = std::fs::metadata(path).ok()?;
        let modified = metadata.modified().ok()?;
        let nanos = match modified.duration_since(std::time::UNIX_EPOCH) {
            Ok(duration) => duration.as_nanos() as i128,
            Err(error) => -(error.duration().as_nanos() as i128),
        };
        let secs = nanos.div_euclid(1_000_000_000);
        let subsec_nanos = nanos.rem_euclid(1_000_000_000) as u32;
        Some(Self {
            len: metadata.len(),
            modified_secs: secs.clamp(i64::MIN as i128, i64::MAX as i128) as i64,
            modified_nanos: subsec_nanos,
        })
    }

    fn modified_key(self) -> (i64, u32) {
        (self.modified_secs, self.modified_nanos)
    }

    fn time(self) -> DateTime<Utc> {
        DateTime::from_timestamp(self.modified_secs, self.modified_nanos)
            .unwrap_or_else(|| DateTime::<Utc>::from(std::time::UNIX_EPOCH))
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum CachedHeader {
    Codex {
        id: String,
        cwd: PathBuf,
        title: Option<String>,
    },
    Claude {
        cwd: PathBuf,
        title: Option<String>,
    },
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct CachedHeaderEntry {
    fingerprint: FileFingerprint,
    header: CachedHeader,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct HeaderScanCacheFile {
    entries: BTreeMap<String, CachedHeaderEntry>,
}

#[derive(Debug, Default)]
pub(crate) struct HeaderScanCache {
    file: Mutex<HeaderScanCacheFile>,
}

impl HeaderScanCache {
    const FILE_NAME: &'static str = "headers-v1.json";
    const ENTRY_LIMIT: usize = 2048;

    fn load(cache_dir: &Path) -> Self {
        let file = std::fs::read_to_string(cache_dir.join(Self::FILE_NAME))
            .ok()
            .and_then(|text| serde_json::from_str::<HeaderScanCacheFile>(&text).ok())
            .unwrap_or_default();
        Self {
            file: Mutex::new(file),
        }
    }

    fn save(&self, cache_dir: &Path) {
        let mut file = self
            .file
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while file.entries.len() > Self::ENTRY_LIMIT {
            let Some(oldest) = file.entries.keys().next().cloned() else {
                break;
            };
            file.entries.remove(&oldest);
        }
        let Ok(mut temporary) = tempfile::NamedTempFile::new_in(cache_dir) else {
            return;
        };
        let mut writer = BufWriter::new(&mut temporary);
        if serde_json::to_writer(&mut writer, &*file).is_ok()
            && std::io::Write::flush(&mut writer).is_ok()
        {
            drop(writer);
            let _ = temporary.persist(cache_dir.join(Self::FILE_NAME));
        }
        drop(file);
    }

    fn get(&self, key: &str, fingerprint: FileFingerprint) -> Option<CachedHeader> {
        self.file
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entries
            .get(key)
            .filter(|entry| entry.fingerprint == fingerprint)
            .map(|entry| entry.header.clone())
    }

    fn insert(&self, key: String, fingerprint: FileFingerprint, header: CachedHeader) {
        self.file
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entries
            .insert(
                key,
                CachedHeaderEntry {
                    fingerprint,
                    header,
                },
            );
    }

    pub(crate) fn codex(
        &self,
        path: &Path,
        fingerprint: FileFingerprint,
    ) -> Option<(String, PathBuf, Option<String>)> {
        let key = format!("codex:{}", path.display());
        match self.get(&key, fingerprint) {
            Some(CachedHeader::Codex { id, cwd, title }) => Some((id, cwd, title)),
            _ => None,
        }
    }

    pub(crate) fn insert_codex(
        &self,
        path: &Path,
        fingerprint: FileFingerprint,
        id: &str,
        cwd: &Path,
        title: Option<&str>,
    ) {
        self.insert(
            format!("codex:{}", path.display()),
            fingerprint,
            CachedHeader::Codex {
                id: id.to_owned(),
                cwd: cwd.to_path_buf(),
                title: title.map(str::to_owned),
            },
        );
    }

    pub(crate) fn claude(
        &self,
        path: &Path,
        fingerprint: FileFingerprint,
    ) -> Option<(PathBuf, Option<String>)> {
        let key = format!("claude:{}", path.display());
        match self.get(&key, fingerprint) {
            Some(CachedHeader::Claude { cwd, title }) => Some((cwd, title)),
            _ => None,
        }
    }

    pub(crate) fn insert_claude(
        &self,
        path: &Path,
        fingerprint: FileFingerprint,
        cwd: &Path,
        title: Option<&str>,
    ) {
        self.insert(
            format!("claude:{}", path.display()),
            fingerprint,
            CachedHeader::Claude {
                cwd: cwd.to_path_buf(),
                title: title.map(str::to_owned),
            },
        );
    }
}

fn prune_scan_cache(cache_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(cache_dir) else {
        return;
    };
    let mut caches: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.len() == 69
                        && name.ends_with(".json")
                        && name[..64].bytes().all(|byte| byte.is_ascii_hexdigit())
                })
        })
        .filter_map(|path| Some((std::fs::metadata(&path).ok()?.modified().ok()?, path)))
        .collect();
    caches.sort_by_key(|(modified, _)| *modified);
    while caches.len() > 16 {
        let (_, path) = caches.remove(0);
        let _ = std::fs::remove_file(path);
    }
}

fn scan_key(stores: &Stores) -> String {
    let mut hash = Sha256::new();
    let mut files = Vec::new();
    for (account, home) in &stores.codex {
        hash.update(format!("codex:{}:{}\n", account.id, home.display()));
        files.push(home.join("session_index.jsonl"));
        collect_fingerprint_tree(&home.join("sessions"), 0, 4, &mut files, &|name| {
            name.starts_with("rollout-") && name.ends_with(".jsonl")
        });
    }
    for (account, home) in &stores.claude {
        hash.update(format!("claude:{}:{}\n", account.id, home.display()));
        collect_fingerprint_tree(&home.join("projects"), 0, 2, &mut files, &|name| {
            name.ends_with(".jsonl") && !name.starts_with("agent-")
        });
    }
    if let Some((account, db)) = &stores.devin {
        hash.update(format!("devin:{}:{}\n", account.id, db.display()));
        files.push(db.clone());
        let mut wal = db.as_os_str().to_os_string();
        wal.push("-wal");
        files.push(PathBuf::from(wal));
    }
    if let Some((account, dir)) = &stores.cursor {
        hash.update(format!("cursor:{}:{}\n", account.id, dir.display()));
        collect_fingerprint_tree(dir, 0, 1, &mut files, &|name| {
            matches!(name, "meta.json" | "store.db" | "store.db-wal")
        });
    }
    let chunks: Vec<String> = if files.len() < 512 {
        vec![fingerprint_chunk(&files)]
    } else {
        files.par_chunks(256).map(fingerprint_chunk).collect()
    };
    for chunk in chunks {
        hash.update(chunk);
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = hash.finalize();
    let mut key = String::with_capacity(digest.len() * 2);
    for byte in digest {
        key.push(HEX[usize::from(byte >> 4)] as char);
        key.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    key
}

fn collect_fingerprint_tree(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    files: &mut Vec<PathBuf>,
    wanted: &dyn Fn(&str) -> bool,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::path);
    for entry in entries {
        let path = entry.path();
        let is_dir = entry.file_type().map_or_else(
            |_| path.is_dir(),
            |kind| kind.is_dir() || (kind.is_symlink() && path.is_dir()),
        );
        if is_dir && depth < max_depth {
            collect_fingerprint_tree(&path, depth + 1, max_depth, files, wanted);
        } else if !is_dir
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(wanted)
        {
            files.push(path);
        }
    }
}

fn fingerprint_chunk(paths: &[PathBuf]) -> String {
    let mut out = String::with_capacity(paths.len() * 96);
    for path in paths {
        write_fingerprint(&mut out, path);
    }
    out
}

fn write_fingerprint(out: &mut String, path: &Path) {
    use std::fmt::Write as _;
    let Some(fingerprint) = FileFingerprint::at(path) else {
        writeln!(out, "missing:{}", path.display()).unwrap();
        return;
    };
    writeln!(
        out,
        "file:{}:{}:{}:{}",
        path.display(),
        fingerprint.len,
        fingerprint.modified_secs,
        fingerprint.modified_nanos
    )
    .unwrap();
}

pub fn scan(stores: &Stores) -> Vec<Found> {
    scan_with_cache(stores, None)
}

fn scan_with_cache(stores: &Stores, cache: Option<&HeaderScanCache>) -> Vec<Found> {
    let mut found = Vec::new();
    for (account, home) in &stores.codex {
        found.extend(codex::scan(account, home, PER_STORE, cache));
    }
    for (account, home) in &stores.claude {
        found.extend(claude::scan(account, home, PER_STORE, cache));
    }
    if let Some((account, db)) = &stores.devin {
        found.extend(devin::scan(account, db, PER_STORE));
    }
    if let Some((account, dir)) = &stores.cursor {
        found.extend(cursor::scan(account, dir, PER_STORE));
    }
    found
}

pub fn load(source: &Source) -> Result<Vec<AgentEvent>, String> {
    let builder = match source {
        Source::Codex(path) => codex::load(path)?,
        Source::Claude(path) => claude::load(path)?,
        Source::Devin { db, id } => devin::load(db, id)?,
        Source::Cursor { db, id } => cursor::load(db, id)?,
    };
    Ok(builder.finish())
}

pub fn load_without_tool_outputs(source: &Source) -> Result<Vec<AgentEvent>, String> {
    let builder = match source {
        Source::Codex(path) => codex::load_light(path)?,
        Source::Claude(path) => claude::load_light(path)?,
        Source::Devin { db, id } => devin::load(db, id)?,
        Source::Cursor { db, id } => cursor::load(db, id)?,
    };
    Ok(builder.finish())
}

pub fn load_complete(source: &Source, tool_content: bool) -> Result<Vec<AgentEvent>, String> {
    let builder = match (source, tool_content) {
        (Source::Codex(path), true) => codex::load_complete(path)?,
        (Source::Codex(path), false) => codex::load_light_complete(path)?,
        (Source::Claude(path), true) => claude::load_complete(path)?,
        (Source::Claude(path), false) => claude::load_light_complete(path)?,
        (Source::Devin { db, id }, _) => devin::load(db, id)?,
        (Source::Cursor { db, id }, _) => cursor::load(db, id)?,
    };
    Ok(builder.finish_unbounded())
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CachedEvents {
    len: u64,
    modified_secs: i64,
    modified_nanos: u32,
    events: Vec<AgentEvent>,
}

fn event_cache_key(kind: &str, path: &Path, tool_content: bool) -> String {
    let mut hash = Sha256::new();
    hash.update(b"hyperlattice-history-events-v1\0");
    hash.update(kind.as_bytes());
    hash.update([0]);
    hash.update([u8::from(tool_content)]);
    hash.update(path.as_os_str().as_encoded_bytes());
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[derive(serde::Deserialize)]
struct CachedEventsHeader {
    len: u64,
    modified_secs: i64,
    modified_nanos: u32,
}

pub fn cached_events_fresh(source: &Source, cache_dir: &Path, tool_content: bool) -> bool {
    let (kind, path) = match source {
        Source::Codex(path) => ("codex", path),
        Source::Claude(path) => ("claude", path),
        Source::Devin { .. } | Source::Cursor { .. } => return false,
    };
    let Some(fingerprint) = FileFingerprint::at(path) else {
        return false;
    };
    let cache = cache_dir.join(event_cache_key(kind, path, tool_content));
    std::fs::File::open(cache)
        .ok()
        .and_then(|file| bincode::deserialize_from::<_, CachedEventsHeader>(file).ok())
        .is_some_and(|cached| {
            cached.len == fingerprint.len
                && cached.modified_secs == fingerprint.modified_secs
                && cached.modified_nanos == fingerprint.modified_nanos
        })
}

pub fn load_cached(source: &Source, cache_dir: &Path) -> Result<Vec<AgentEvent>, String> {
    load_cached_inner(source, cache_dir, false, true)
}

pub fn load_cached_complete(
    source: &Source,
    cache_dir: &Path,
    tool_content: bool,
) -> Result<Vec<AgentEvent>, String> {
    load_cached_inner(source, cache_dir, true, tool_content)
}

fn load_cached_inner(
    source: &Source,
    cache_dir: &Path,
    complete: bool,
    tool_content: bool,
) -> Result<Vec<AgentEvent>, String> {
    let load_events = || {
        if complete {
            load_complete(source, tool_content)
        } else if tool_content {
            load(source)
        } else {
            load_without_tool_outputs(source)
        }
    };
    let (kind, path) = match source {
        Source::Codex(path) => ("codex", path),
        Source::Claude(path) => ("claude", path),
        Source::Devin { .. } | Source::Cursor { .. } => return load_events(),
    };
    let Some(fingerprint) = FileFingerprint::at(path) else {
        return load_events();
    };
    let cache = cache_dir.join(event_cache_key(kind, path, tool_content));
    if let Ok(file) = std::fs::File::open(&cache)
        && let Ok(cached) =
            bincode::deserialize_from::<_, CachedEvents>(std::io::BufReader::new(file))
        && cached.len == fingerprint.len
        && cached.modified_secs == fingerprint.modified_secs
        && cached.modified_nanos == fingerprint.modified_nanos
    {
        return Ok(cached.events);
    }
    let events = load_events()?;
    #[derive(serde::Serialize)]
    struct CachedEventsRef<'a> {
        len: u64,
        modified_secs: i64,
        modified_nanos: u32,
        events: &'a [AgentEvent],
    }
    if std::fs::create_dir_all(cache_dir).is_ok()
        && let Ok(mut temporary) = tempfile::NamedTempFile::new_in(cache_dir)
    {
        use std::io::Write;
        let written = {
            let mut writer = std::io::BufWriter::new(&mut temporary);
            bincode::serialize_into(
                &mut writer,
                &CachedEventsRef {
                    len: fingerprint.len,
                    modified_secs: fingerprint.modified_secs,
                    modified_nanos: fingerprint.modified_nanos,
                    events: &events,
                },
            )
            .is_ok()
                && writer.flush().is_ok()
        };
        if written {
            let _ = temporary.persist(cache);
        }
    }
    Ok(events)
}

const SEARCH_CACHE_MAGIC: &[u8; 8] = b"HLSRCH04";
const SEARCH_FILTER_BYTES: usize = 8192;
const SEARCH_CACHE_HEADER: usize = 8 + 8 + 8 + 4 + 8 + SEARCH_FILTER_BYTES;

fn search_cache_key(kind: &str, path: &Path) -> String {
    let mut hash = Sha256::new();
    hash.update(b"hyperlattice-history-search-v3\0");
    hash.update(kind.as_bytes());
    hash.update([0]);
    hash.update(path.as_os_str().as_encoded_bytes());
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn search_filter_set(filter: &mut [u8; SEARCH_FILTER_BYTES], pair: &[u8]) {
    let bit = ((pair[0] as usize) << 8) | pair[1] as usize;
    filter[bit / 8] |= 1 << (bit % 8);
}

fn search_filter_has(filter: &[u8; SEARCH_FILTER_BYTES], pair: &[u8]) -> bool {
    let bit = ((pair[0] as usize) << 8) | pair[1] as usize;
    filter[bit / 8] & (1 << (bit % 8)) != 0
}

fn search_filter_add(filter: &mut [u8; SEARCH_FILTER_BYTES], text: &[u8]) {
    for pair in text.windows(2) {
        search_filter_set(filter, pair);
    }
}

fn search_filter_rules_out(filter: &[u8; SEARCH_FILTER_BYTES], needle: &[u8]) -> bool {
    needle.len() >= 2
        && needle
            .windows(2)
            .any(|pair| !search_filter_has(filter, pair))
}

fn count_search_cache(
    mut file: std::fs::File,
    fingerprint: FileFingerprint,
    needle: &[u8],
) -> Option<usize> {
    use std::io::Read;
    let mut header = [0; SEARCH_CACHE_HEADER];
    file.read_exact(&mut header).ok()?;
    if &header[..8] != SEARCH_CACHE_MAGIC {
        return None;
    }
    let read_u64 =
        |offset: usize| u64::from_le_bytes(header[offset..offset + 8].try_into().unwrap());
    let len = read_u64(8);
    let secs = i64::from_le_bytes(header[16..24].try_into().unwrap());
    let nanos = u32::from_le_bytes(header[24..28].try_into().unwrap());
    let events = read_u64(28) as usize;
    if len != fingerprint.len
        || secs != fingerprint.modified_secs
        || nanos != fingerprint.modified_nanos
    {
        return None;
    }
    let filter: &[u8; SEARCH_FILTER_BYTES] = header[36..SEARCH_CACHE_HEADER].try_into().ok()?;
    if search_filter_rules_out(filter, needle) {
        return Some(0);
    }
    let mut reader = BufReader::with_capacity(128 * 1024, file);
    let mut matches = 0;
    for _ in 0..events {
        let mut len_bytes = [0; 4];
        reader.read_exact(&mut len_bytes).ok()?;
        let text_len = u32::from_le_bytes(len_bytes) as usize;
        if stream_contains(&mut reader, text_len, needle)? {
            matches += 1;
        }
    }
    let mut trailing = [0];
    (reader.read(&mut trailing).ok()? == 0).then_some(matches)
}

fn stream_contains<R: Read>(reader: &mut R, mut remaining: usize, needle: &[u8]) -> Option<bool> {
    const CHUNK: usize = 64 * 1024;
    let can_match = needle.len() <= remaining;
    let overlap = needle.len().saturating_sub(1);
    let mut tail = if can_match {
        Vec::with_capacity(overlap.saturating_add(CHUNK))
    } else {
        Vec::new()
    };
    let mut buffer = vec![0; CHUNK.min(remaining)];
    let mut found = needle.is_empty();
    while remaining > 0 {
        let amount = buffer.len().min(remaining);
        let read = reader.read(&mut buffer[..amount]).ok()?;
        if read == 0 {
            return None;
        }
        remaining -= read;
        if !found && can_match {
            tail.extend_from_slice(&buffer[..read]);
            if memchr::memmem::find(&tail, needle).is_some() {
                found = true;
                tail.clear();
            } else {
                let keep = overlap.min(tail.len());
                tail.drain(..tail.len() - keep);
            }
        }
    }
    Some(found)
}

fn count_and_write_search_cache(
    path: &Path,
    dir: &Path,
    fingerprint: FileFingerprint,
    events: &[AgentEvent],
    needle: &[u8],
) -> usize {
    if std::fs::create_dir_all(dir).is_err() {
        return events
            .iter()
            .filter(|event| {
                memchr::memmem::find(
                    fold_search_string(event_search_text(event)).as_bytes(),
                    needle,
                )
                .is_some()
            })
            .count();
    }
    let mut matches = 0;
    let mut filter = [0; SEARCH_FILTER_BYTES];
    let mut text = String::new();
    let write_result = tempfile::NamedTempFile::new_in(dir)
        .ok()
        .and_then(|mut file| {
            use std::io::Write;
            let header_ok = {
                let mut writer = BufWriter::new(&mut file);
                let mut ok = writer
                    .write_all(SEARCH_CACHE_MAGIC)
                    .and_then(|()| writer.write_all(&fingerprint.len.to_le_bytes()))
                    .and_then(|()| writer.write_all(&fingerprint.modified_secs.to_le_bytes()))
                    .and_then(|()| writer.write_all(&fingerprint.modified_nanos.to_le_bytes()))
                    .and_then(|()| writer.write_all(&(events.len() as u64).to_le_bytes()))
                    .and_then(|()| writer.write_all(&[0; SEARCH_FILTER_BYTES]))
                    .is_ok();
                for event in events {
                    if !ok {
                        break;
                    }
                    text.clear();
                    append_event_search_text(&mut text, event);
                    let mut lowered = fold_search_string(std::mem::take(&mut text));
                    search_filter_add(&mut filter, lowered.as_bytes());
                    if memchr::memmem::find(lowered.as_bytes(), needle).is_some() {
                        matches += 1;
                    }
                    ok = writer
                        .write_all(&(lowered.len() as u32).to_le_bytes())
                        .and_then(|()| writer.write_all(lowered.as_bytes()))
                        .is_ok();
                    lowered.clear();
                    text = lowered;
                }
                ok && writer.flush().is_ok()
            };
            if !header_ok {
                return None;
            }
            file.seek(SeekFrom::Start(36)).ok()?;
            std::io::Write::write_all(&mut file, &filter).ok()?;
            file.persist(path).ok()?;
            Some(())
        });
    let _ = write_result;
    matches
}

pub fn count_matches_cached(
    source: &Source,
    cache_root: &Path,
    query: &str,
    truncate_turn: Option<usize>,
) -> Result<usize, String> {
    let folded_query = fold_search_text(query);
    if folded_query.is_empty() {
        return Ok(0);
    }
    let needle = folded_query.clone().into_bytes();
    let direct_count = |events: Vec<AgentEvent>| {
        truncate_turn
            .map(|turn| truncate(&events, turn))
            .unwrap_or(events)
            .iter()
            .filter(|event| event_matches_folded_search(event, &folded_query))
            .count()
    };
    if truncate_turn.is_some() {
        return Ok(direct_count(load_cached_complete(
            source,
            &cache_root.join("history-events-complete"),
            true,
        )?));
    }
    let (kind, path) = match source {
        Source::Codex(path) => ("codex", path),
        Source::Claude(path) => ("claude", path),
        Source::Devin { .. } | Source::Cursor { .. } => {
            return Ok(direct_count(load_complete(source, true)?));
        }
    };
    let Some(fingerprint) = FileFingerprint::at(path) else {
        return Ok(direct_count(load_complete(source, true)?));
    };
    let search_dir = cache_root.join("history-search-events");
    let cache = search_dir.join(search_cache_key(kind, path));
    if let Ok(file) = std::fs::File::open(&cache)
        && let Some(matches) = count_search_cache(file, fingerprint, &needle)
    {
        return Ok(matches);
    }
    if ascii_file_may_contain(path, query) == Some(false)
        && !cached_events_fresh(source, &cache_root.join("history-events-complete"), true)
    {
        return Ok(0);
    }
    let event_cache_dir = cache_root.join("history-events-complete");
    let events = if cached_events_fresh(source, &event_cache_dir, true) {
        load_cached_complete(source, &event_cache_dir, true)?
    } else {
        load_complete(source, true)?
    };
    Ok(count_and_write_search_cache(
        &cache,
        &search_dir,
        fingerprint,
        &events,
        &needle,
    ))
}

pub fn turn_ids(source: &Source) -> Result<(Vec<String>, usize), String> {
    match source {
        Source::Codex(path) => codex::turn_ids(path),
        Source::Claude(_) | Source::Devin { .. } | Source::Cursor { .. } => Ok((Vec::new(), 0)),
    }
}

pub fn truncate(events: &[AgentEvent], turn: usize) -> Vec<AgentEvent> {
    let mut seen = 0;
    let mut end = events.len();
    for (index, event) in events.iter().enumerate() {
        if matches!(event, AgentEvent::UserMessage(_)) {
            if seen == turn {
                end = index;
                break;
            }
            seen += 1;
        }
    }
    events[..end].to_vec()
}

fn clipped_output(text: &str) -> String {
    clip(text.trim(), MAX_OUTPUT)
}

#[derive(Default)]
pub(super) struct OutputText(pub String);

struct OutputTextVisitor;

impl<'de> Visitor<'de> for OutputTextVisitor {
    type Value = OutputText;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("tool output")
    }

    fn visit_bool<E>(self, _: bool) -> Result<OutputText, E> {
        Ok(OutputText(String::new()))
    }

    fn visit_i64<E>(self, _: i64) -> Result<OutputText, E> {
        Ok(OutputText(String::new()))
    }

    fn visit_u64<E>(self, _: u64) -> Result<OutputText, E> {
        Ok(OutputText(String::new()))
    }

    fn visit_f64<E>(self, _: f64) -> Result<OutputText, E> {
        Ok(OutputText(String::new()))
    }

    fn visit_unit<E>(self) -> Result<OutputText, E> {
        Ok(OutputText(String::new()))
    }

    fn visit_str<E>(self, text: &str) -> Result<OutputText, E> {
        Ok(OutputText(clipped_output(text)))
    }

    fn visit_string<E>(self, text: String) -> Result<OutputText, E> {
        Ok(OutputText(clipped_output(&text)))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<OutputText, A::Error> {
        let mut text = String::new();
        let mut first = true;
        while let Some(part) = seq.next_element::<Value>()? {
            let part = match part {
                Value::String(text) => Some(text),
                other => other["text"].as_str().map(str::to_owned),
            };
            if let Some(part) = part {
                if !first {
                    text.push('\n');
                }
                first = false;
                text.push_str(&part);
            }
        }
        Ok(OutputText(clipped_output(&text)))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<OutputText, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(OutputText(String::new()))
    }
}

impl<'de> serde::Deserialize<'de> for OutputText {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(OutputTextVisitor)
    }
}

fn append_capped(line: &mut Vec<u8>, bytes: &[u8]) {
    let room = (MAX_HISTORY_LINE_BYTES + 1).saturating_sub(line.len());
    line.extend_from_slice(&bytes[..bytes.len().min(room)]);
}

fn parse_history_line<T: DeserializeOwned>(bytes: &[u8], markers: &[&str]) -> Option<T> {
    if bytes.len() > MAX_HISTORY_LINE_BYTES {
        return None;
    }
    if markers
        .iter()
        .any(|marker| memchr::memmem::find(bytes, marker.as_bytes()).is_some())
    {
        sonic_rs::from_slice(bytes).ok()
    } else {
        None
    }
}

#[derive(Clone, Copy, PartialEq)]
enum StripContext {
    Root,
    Payload,
    Message,
    Block,
    Other,
}

#[derive(Clone, Copy, PartialEq)]
enum StripArrayContext {
    Blocks,
    Other,
}

struct OutputStripScanner<'a> {
    bytes: &'a [u8],
    position: usize,
    ranges: Vec<(usize, usize)>,
    output_record: bool,
    root_user: bool,
    block_tool_result: bool,
    claude_text_or_unknown: bool,
}

impl<'a> OutputStripScanner<'a> {
    fn skip_whitespace(&mut self) {
        while matches!(
            self.bytes.get(self.position),
            Some(b' ' | b'\t' | b'\r' | b'\n')
        ) {
            self.position += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_whitespace();
        self.bytes.get(self.position).copied()
    }

    fn scan_string(&mut self) -> Option<(usize, usize)> {
        if self.bytes.get(self.position) != Some(&b'"') {
            return None;
        }
        let start = self.position + 1;
        let mut cursor = start;
        loop {
            let quote = memchr::memchr(b'"', &self.bytes[cursor..]).map(|index| cursor + index)?;
            let mut slashes = 0;
            let mut before = quote;
            while before > 0 && self.bytes[before - 1] == b'\\' {
                slashes += 1;
                before -= 1;
            }
            if slashes % 2 == 0 {
                self.position = quote + 1;
                return Some((start, quote));
            }
            cursor = quote + 1;
        }
    }

    fn consume_literal(&mut self, literal: &[u8]) -> bool {
        if self.bytes[self.position..].starts_with(literal) {
            self.position += literal.len();
            true
        } else {
            false
        }
    }

    fn parse_number(&mut self) -> bool {
        if self.bytes.get(self.position) == Some(&b'-') {
            self.position += 1;
        }
        let digit = matches!(self.bytes.get(self.position), Some(b'0'..=b'9'));
        while matches!(self.bytes.get(self.position), Some(b'0'..=b'9')) {
            self.position += 1;
        }
        if matches!(self.bytes.get(self.position), Some(b'.')) {
            self.position += 1;
            while matches!(self.bytes.get(self.position), Some(b'0'..=b'9')) {
                self.position += 1;
            }
        }
        if matches!(self.bytes.get(self.position), Some(b'e' | b'E')) {
            self.position += 1;
            if matches!(self.bytes.get(self.position), Some(b'+' | b'-')) {
                self.position += 1;
            }
            while matches!(self.bytes.get(self.position), Some(b'0'..=b'9')) {
                self.position += 1;
            }
        }
        digit
    }

    fn parse_value(&mut self, depth: usize) -> bool {
        if depth > 64 {
            return false;
        }
        match self.peek() {
            Some(b'"') => self.scan_string().is_some(),
            Some(b'{') => self.parse_object(depth + 1, StripContext::Other),
            Some(b'[') => self.parse_array(depth + 1, StripArrayContext::Other),
            Some(b't') => self.consume_literal(b"true"),
            Some(b'f') => self.consume_literal(b"false"),
            Some(b'n') => self.consume_literal(b"null"),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            _ => false,
        }
    }

    fn parse_object(&mut self, depth: usize, context: StripContext) -> bool {
        if depth > 64 || self.bytes.get(self.position) != Some(&b'{') {
            return false;
        }
        self.position += 1;
        if self.peek() == Some(b'}') {
            self.position += 1;
            return true;
        }
        loop {
            if self.peek() != Some(b'"') {
                return false;
            }
            let Some(key) = self.scan_string() else {
                return false;
            };
            if self.peek() != Some(b':') {
                return false;
            }
            self.position += 1;
            let value = self.peek();
            let key = &self.bytes[key.0..key.1];
            if context == StripContext::Block && key.contains(&b'\\') {
                self.claude_text_or_unknown = true;
            }
            let parsed = match (context, key, value) {
                (StripContext::Root, b"type", Some(b'"')) => {
                    if let Some((start, end)) = self.scan_string() {
                        self.root_user = &self.bytes[start..end] == b"user";
                        true
                    } else {
                        false
                    }
                }
                (StripContext::Root, b"payload", Some(b'{')) => {
                    self.parse_object(depth + 1, StripContext::Payload)
                }
                (StripContext::Root, b"message", Some(b'{')) => {
                    self.parse_object(depth + 1, StripContext::Message)
                }
                (StripContext::Message, b"content", Some(b'[')) => {
                    self.parse_array(depth + 1, StripArrayContext::Blocks)
                }
                (StripContext::Payload, b"type", Some(b'"')) => {
                    if let Some((start, end)) = self.scan_string() {
                        let value = &self.bytes[start..end];
                        self.output_record =
                            matches!(value, b"function_call_output" | b"custom_tool_call_output");
                        true
                    } else {
                        false
                    }
                }
                (StripContext::Payload, b"output", Some(b'"')) => {
                    if let Some((start, end)) = self.scan_string() {
                        self.ranges.push((start, end));
                        true
                    } else {
                        false
                    }
                }
                (StripContext::Block, b"type", Some(b'"')) => {
                    if let Some((start, end)) = self.scan_string() {
                        let value = &self.bytes[start..end];
                        self.block_tool_result = value == b"tool_result";
                        if !self.block_tool_result {
                            self.claude_text_or_unknown = true;
                        }
                        true
                    } else {
                        false
                    }
                }
                (StripContext::Block, b"content", Some(b'"')) if self.block_tool_result => {
                    if let Some((start, end)) = self.scan_string() {
                        self.ranges.push((start, end));
                        true
                    } else {
                        false
                    }
                }
                _ => self.parse_value(depth + 1),
            };
            if !parsed {
                return false;
            }
            match self.peek() {
                Some(b',') => self.position += 1,
                Some(b'}') => {
                    self.position += 1;
                    return true;
                }
                _ => return false,
            }
        }
    }

    fn parse_array(&mut self, depth: usize, context: StripArrayContext) -> bool {
        if depth > 64 || self.bytes.get(self.position) != Some(&b'[') {
            return false;
        }
        self.position += 1;
        if self.peek() == Some(b']') {
            self.position += 1;
            return true;
        }
        loop {
            let parsed = if context == StripArrayContext::Blocks && self.peek() == Some(b'{') {
                self.block_tool_result = false;
                self.parse_object(depth + 1, StripContext::Block)
            } else {
                self.parse_value(depth + 1)
            };
            if !parsed {
                return false;
            }
            match self.peek() {
                Some(b',') => self.position += 1,
                Some(b']') => {
                    self.position += 1;
                    return true;
                }
                _ => return false,
            }
        }
    }
}

// Light exports never render output payloads. Once a payload or content block is
// known to be output-only, even malformed contents cannot affect the rendered
// events; the transformed line is still parsed normally so all other fields are
// validated.
pub(super) fn strip_light_outputs(line: &[u8]) -> Option<Vec<u8>> {
    let mut scanner = OutputStripScanner {
        bytes: line,
        position: 0,
        ranges: Vec::new(),
        output_record: false,
        root_user: false,
        block_tool_result: false,
        claude_text_or_unknown: false,
    };
    if scanner.peek() != Some(b'{')
        || !scanner.parse_object(0, StripContext::Root)
        || scanner.peek().is_some()
        || !(scanner.output_record || (scanner.root_user && !scanner.claude_text_or_unknown))
        || scanner.ranges.is_empty()
    {
        return None;
    }
    let mut stripped = Vec::with_capacity(line.len().min(4096));
    let mut copied = 0;
    for (start, end) in scanner.ranges {
        if start < copied {
            return None;
        }
        stripped.extend_from_slice(&line[copied..start]);
        copied = end;
    }
    stripped.extend_from_slice(&line[copied..]);
    Some(stripped)
}

fn lines<T: DeserializeOwned>(
    path: &Path,
    markers: &'static [&'static str],
) -> Result<impl Iterator<Item = T>, String> {
    lines_transformed(path, markers, |_| None)
}

fn lines_transformed<'a, T: DeserializeOwned>(
    path: &Path,
    markers: &'static [&'static str],
    transform: impl Fn(&[u8]) -> Option<Vec<u8>> + 'a,
) -> Result<impl Iterator<Item = T> + 'a, String> {
    let file = std::fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut fragment = Vec::new();
    Ok(std::iter::from_fn(move || {
        loop {
            let mut consume = 0;
            let mut parsed = None;
            let mut end = false;
            {
                let buffer = match reader.fill_buf() {
                    Ok(buffer) => buffer,
                    Err(_) => return None,
                };
                let parse = |line: &[u8]| {
                    let transformed = transform(line);
                    parse_history_line(transformed.as_deref().unwrap_or(line), markers)
                };
                if buffer.is_empty() {
                    if fragment.is_empty() {
                        return None;
                    }
                    parsed = parse(&fragment);
                    fragment.clear();
                    end = true;
                } else if let Some(newline) = memchr::memchr(b'\n', buffer) {
                    consume = newline + 1;
                    let chunk = &buffer[..consume];
                    if fragment.is_empty() {
                        parsed = parse(chunk);
                    } else {
                        append_capped(&mut fragment, chunk);
                        parsed = parse(&fragment);
                        fragment.clear();
                    }
                } else {
                    consume = buffer.len();
                    append_capped(&mut fragment, buffer);
                }
            }
            if consume > 0 {
                reader.consume(consume);
            }
            if parsed.is_some() || end {
                return parsed;
            }
        }
    }))
}

fn ascii_bytes_equal(left: u8, right: u8) -> bool {
    left.eq_ignore_ascii_case(&right)
}

fn ascii_match_at_starless(bytes: &[u8], start: usize, needle: &[u8]) -> bool {
    let mut at = start;
    for wanted in needle {
        while bytes.get(at) == Some(&b'*') {
            at += 1;
        }
        if at >= bytes.len() || !ascii_bytes_equal(bytes[at], *wanted) {
            return false;
        }
        at += 1;
    }
    true
}

enum RawLineScan {
    NoMatch,
    MayMatch,
    Fallback,
}

fn ascii_scan_raw_line(bytes: &[u8], needle: &[u8]) -> RawLineScan {
    if !bytes.is_ascii() {
        return RawLineScan::Fallback;
    }
    let Some((&first, rest)) = needle.split_first() else {
        return RawLineScan::MayMatch;
    };
    if memchr::memmem::find(bytes, b"\\u").is_some() {
        return RawLineScan::Fallback;
    }
    if let Some(&second) = rest.first() {
        let lower = first.to_ascii_lowercase();
        let upper = first.to_ascii_uppercase();
        let mut offset = 0;
        let mut pair_found = false;
        while let Some(found) = memchr::memchr3(lower, upper, b'<', &bytes[offset..]) {
            let start = offset + found;
            if bytes[start] == b'<' {
                return RawLineScan::Fallback;
            }
            let mut next = start + 1;
            while bytes.get(next) == Some(&b'*') {
                next += 1;
            }
            if !pair_found
                && bytes
                    .get(next)
                    .is_some_and(|byte| byte.eq_ignore_ascii_case(&second))
            {
                pair_found = true;
            }
            offset = start + 1;
        }
        if !pair_found {
            return RawLineScan::NoMatch;
        }
    } else {
        let Some(start) = memchr::memchr3(
            first.to_ascii_lowercase(),
            first.to_ascii_uppercase(),
            b'<',
            bytes,
        ) else {
            return RawLineScan::NoMatch;
        };
        if bytes[start] == b'<' {
            return RawLineScan::Fallback;
        }
    }
    let mut offset = 0;
    while let Some(found) = memchr::memchr3(
        b'\\',
        first.to_ascii_lowercase(),
        first.to_ascii_uppercase(),
        &bytes[offset..],
    ) {
        let start = offset + found;
        if bytes[start] == b'\\' {
            if bytes.get(start + 1).is_none_or(|byte| *byte == b'u') {
                return RawLineScan::Fallback;
            }
        } else if ascii_match_at_starless(bytes, start, needle) {
            return RawLineScan::MayMatch;
        }
        offset = start + 1;
    }
    RawLineScan::NoMatch
}
pub fn ascii_file_may_contain(path: &Path, query: &str) -> Option<bool> {
    if query.len() > 1024
        || !query.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b' ' | b'_'
                        | b'-'
                        | b'.'
                        | b','
                        | b':'
                        | b';'
                        | b'@'
                        | b'#'
                        | b'%'
                        | b'('
                        | b')'
                        | b'['
                        | b']'
                        | b'{'
                        | b'}'
                        | b'='
                        | b'+'
                        | b'*'
                        | b'?'
                        | b'!'
                        | b'<'
                        | b'>'
                )
        })
    {
        return None;
    }
    if query.contains('*') || query.contains(' ') {
        return None;
    }
    let needle = query.to_ascii_lowercase().into_bytes();
    let file = std::fs::File::open(path).ok()?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut fragment = Vec::new();
    loop {
        let mut consume = 0;
        let mut matched = false;
        let mut fallback = false;
        let mut end = false;
        {
            let buffer = match reader.fill_buf() {
                Ok(buffer) => buffer,
                Err(_) => return None,
            };
            let scan = |line: &[u8]| {
                if line.len() > MAX_HISTORY_LINE_BYTES {
                    return (false, false);
                }
                match ascii_scan_raw_line(line, &needle) {
                    RawLineScan::NoMatch => (false, false),
                    RawLineScan::MayMatch => (true, false),
                    RawLineScan::Fallback => (false, true),
                }
            };
            if buffer.is_empty() {
                if fragment.is_empty() {
                    return Some(false);
                }
                (matched, fallback) = scan(&fragment);
                end = true;
            } else if let Some(newline) = memchr::memchr(b'\n', buffer) {
                consume = newline + 1;
                let chunk = &buffer[..consume];
                if fragment.is_empty() {
                    (matched, fallback) = scan(chunk);
                } else {
                    append_capped(&mut fragment, chunk);
                    (matched, fallback) = scan(&fragment);
                    fragment.clear();
                }
            } else {
                consume = buffer.len();
                append_capped(&mut fragment, buffer);
            }
        }
        if consume > 0 {
            reader.consume(consume);
        }
        if fallback {
            return None;
        }
        if matched {
            return Some(true);
        }
        if end {
            return Some(false);
        }
    }
}

type LineTransform = fn(&[u8]) -> Option<Vec<u8>>;

fn tail_record<T: DeserializeOwned>(
    bytes: &[u8],
    markers: &'static [&'static str],
    transform: Option<LineTransform>,
) -> Option<T> {
    let transformed = transform.and_then(|transform| transform(bytes));
    let bytes = transformed.as_deref().unwrap_or(bytes);
    if let Some(record) = parse_history_line(bytes, markers) {
        return Some(record);
    }
    if std::str::from_utf8(bytes).is_err()
        && markers
            .iter()
            .any(|marker| memchr::memmem::find(bytes, marker.as_bytes()).is_some())
    {
        serde_json::from_str(&String::from_utf8_lossy(bytes)).ok()
    } else {
        None
    }
}

fn tail_values<T: DeserializeOwned>(
    path: &Path,
    markers: &'static [&'static str],
    transform: Option<LineTransform>,
) -> Result<Option<Vec<T>>, String> {
    let mut file =
        std::fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let length = file
        .metadata()
        .map_err(|error| format!("{}: {error}", path.display()))?
        .len();
    if length <= TAIL_CHUNK as u64 {
        return Ok(None);
    }
    let mut position = length;
    let mut fragments: Vec<Vec<u8>> = Vec::new();
    let mut records = Vec::new();
    let mut scanned = 0u64;
    let mut buffer = vec![0; length.min(TAIL_CHUNK as u64) as usize];
    'chunks: while position > 0 && scanned < LOAD_TAIL_BYTES && records.len() < LOAD_TAIL_RECORDS {
        let size = position.min(TAIL_CHUNK as u64) as usize;
        position -= size as u64;
        scanned += size as u64;
        let chunk = &mut buffer[..size];
        file.seek(SeekFrom::Start(position))
            .and_then(|_| file.read_exact(chunk))
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let mut cursor = chunk.len();
        while let Some(newline) = memchr::memrchr(b'\n', &chunk[..cursor]) {
            let suffix = &chunk[newline + 1..cursor];
            if !suffix.is_empty() || !fragments.is_empty() {
                let line;
                let bytes = if fragments.is_empty() {
                    suffix
                } else {
                    let mut assembled = Vec::with_capacity(
                        suffix.len() + fragments.iter().map(Vec::len).sum::<usize>(),
                    );
                    assembled.extend_from_slice(suffix);
                    for fragment in &fragments {
                        assembled.extend_from_slice(fragment);
                    }
                    line = assembled;
                    &line
                };
                if let Some(value) = tail_record(bytes, markers, transform) {
                    records.push(value);
                }
                fragments.clear();
                if records.len() >= LOAD_TAIL_RECORDS {
                    break 'chunks;
                }
            }
            cursor = newline;
        }
        if cursor > 0 {
            fragments.insert(0, chunk[..cursor].to_vec());
        }
    }
    if position == 0 && !fragments.is_empty() {
        let line = fragments.iter().fold(
            Vec::with_capacity(fragments.iter().map(Vec::len).sum()),
            |mut line, fragment| {
                line.extend_from_slice(fragment);
                line
            },
        );
        if let Some(value) = tail_record(&line, markers, transform) {
            records.push(value);
        }
    }
    if records.is_empty() {
        return Ok(Some(Vec::new()));
    }
    records.reverse();
    Ok(Some(records))
}

fn contains_any_marker(line: &str, markers: &[&str]) -> bool {
    let bytes = line.as_bytes();
    let mut offset = 0;
    while let Some(found) = memchr::memchr(b'"', &bytes[offset..]) {
        let start = offset + found;
        if markers
            .iter()
            .any(|marker| bytes[start..].starts_with(marker.as_bytes()))
        {
            return true;
        }
        offset = start + 1;
    }
    false
}

fn scan_header(path: &Path, mut inspect: impl FnMut(&str) -> bool) {
    let Ok(file) = std::fs::File::open(path) else {
        return;
    };
    let mut reader = BufReader::with_capacity(64 * 1024, file.take(HEADER_BYTES));
    let mut fragment = Vec::new();
    loop {
        let mut consume = 0;
        let mut stop = false;
        let mut end = false;
        {
            let buffer = match reader.fill_buf() {
                Ok(buffer) => buffer,
                Err(_) => break,
            };
            let mut inspect_line = |line: &[u8]| match std::str::from_utf8(line) {
                Ok(line) => !inspect(line),
                Err(_) => true,
            };
            if buffer.is_empty() {
                if !fragment.is_empty() {
                    stop = inspect_line(&fragment);
                }
                end = true;
            } else if let Some(newline) = memchr::memchr(b'\n', buffer) {
                consume = newline + 1;
                let chunk = &buffer[..consume];
                if fragment.is_empty() {
                    stop = inspect_line(chunk);
                } else {
                    append_capped(&mut fragment, chunk);
                    stop = inspect_line(&fragment);
                    fragment.clear();
                }
            } else {
                consume = buffer.len();
                append_capped(&mut fragment, buffer);
            }
        }
        if consume > 0 {
            reader.consume(consume);
        }
        if stop || end {
            break;
        }
    }
}

fn title_from(text: &str) -> Option<String> {
    let text = user_text(text)?;
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    Some(clip(line, 80))
}

fn clip(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((mut end, _)) => {
            while text[end..]
                .chars()
                .next()
                .is_some_and(unicode_normalization::char::is_combining_mark)
            {
                end += text[end..].chars().next().unwrap().len_utf8();
            }
            if end == text.len() {
                text.to_owned()
            } else {
                format!("{}…", &text[..end])
            }
        }
        None => text.to_owned(),
    }
}

fn user_text(text: &str) -> Option<String> {
    if let Some(start) = text.find("<user_request>") {
        let inner = &text[start + "<user_request>".len()..];
        let inner = inner
            .split("</user_request>")
            .next()
            .unwrap_or(inner)
            .trim();
        return (!inner.is_empty()).then(|| inner.to_owned());
    }
    let mut rest = text.trim();
    while let Some(tag) = rest
        .strip_prefix('<')
        .and_then(|tail| tail.split(['>', ' ', '\n']).next())
        .filter(|tag| {
            !tag.is_empty()
                && tag
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        })
    {
        let close = format!("</{tag}>");
        let end = rest.find(&close)?;
        rest = rest[end + close.len()..].trim_start();
    }
    let rest = rest.trim();
    if rest.is_empty() || rest.starts_with("# AGENTS.md instructions") {
        return None;
    }
    Some(rest.to_owned())
}

fn text_of(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(parts) => {
            let mut out = String::new();
            let mut first = true;
            for part in parts {
                let text = match part {
                    Value::String(text) => Some(text.as_str()),
                    _ => part["text"].as_str(),
                };
                if let Some(text) = text {
                    if !first {
                        out.push('\n');
                    }
                    first = false;
                    out.push_str(text);
                }
            }
            out
        }
        _ => String::new(),
    }
}

fn tool_kind(name: &str) -> ToolKind {
    let name = name.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| name.contains(word));
    if has(&["edit", "write", "patch", "replace", "create"]) {
        ToolKind::Edit
    } else if has(&["read", "view", "open"]) {
        ToolKind::Read
    } else if has(&["grep", "search", "glob", "find", "list"]) {
        ToolKind::Search
    } else if has(&["exec", "shell", "bash", "command", "run", "terminal"]) {
        ToolKind::Execute
    } else if has(&["fetch", "web", "http"]) {
        ToolKind::Fetch
    } else {
        ToolKind::Other
    }
}

struct ToolInput {
    command: Option<Value>,
    cmd: Option<Value>,
    file_path: Option<Value>,
    path: Option<Value>,
    pattern: Option<Value>,
    query: Option<Value>,
    url: Option<Value>,
    skill: Option<Value>,
}

impl<'de> serde::Deserialize<'de> for ToolInput {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct InputVisitor;

        impl<'de> Visitor<'de> for InputVisitor {
            type Value = ToolInput;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a tool input object")
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                #[derive(serde::Deserialize)]
                struct Fields {
                    command: Option<Value>,
                    cmd: Option<Value>,
                    file_path: Option<Value>,
                    path: Option<Value>,
                    pattern: Option<Value>,
                    query: Option<Value>,
                    url: Option<Value>,
                    skill: Option<Value>,
                }

                let fields =
                    <Fields as serde::Deserialize>::deserialize(MapAccessDeserializer::new(map))?;
                Ok(ToolInput {
                    command: fields.command,
                    cmd: fields.cmd,
                    file_path: fields.file_path,
                    path: fields.path,
                    pattern: fields.pattern,
                    query: fields.query,
                    url: fields.url,
                    skill: fields.skill,
                })
            }
        }

        deserializer.deserialize_map(InputVisitor)
    }
}

impl ToolInput {
    fn detail(self) -> Option<String> {
        [
            self.command,
            self.cmd,
            self.file_path,
            self.path,
            self.pattern,
            self.query,
            self.url,
            self.skill,
        ]
        .into_iter()
        .flatten()
        .find_map(|value| value_text(&value))
    }
}

fn value_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => {
            let mut out = String::new();
            let mut first = true;
            for text in parts.iter().filter_map(Value::as_str) {
                if !first {
                    out.push(' ');
                }
                first = false;
                out.push_str(text);
            }
            Some(out)
        }
        _ => None,
    }
}

fn value_detail(input: &Value) -> Option<String> {
    [
        "command",
        "cmd",
        "file_path",
        "path",
        "pattern",
        "query",
        "url",
        "skill",
    ]
    .iter()
    .find_map(|key| value_text(&input[*key]))
    .or_else(|| input.as_str().map(str::to_owned))
}

fn tool_title(name: &str, input: &Value) -> String {
    let detail = match input {
        Value::String(text) => match serde_json::from_str::<ToolInput>(text) {
            Ok(parsed) => parsed.detail(),
            Err(_) => match serde_json::from_str::<Value>(text) {
                Ok(parsed) => value_detail(&parsed),
                Err(_) => value_detail(input),
            },
        },
        other => value_detail(other),
    };
    let line = detail.as_deref().and_then(|detail| {
        detail
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with("//") && !line.starts_with('#'))
    });
    let title = match line {
        Some(line) => format!("{name}  {line}"),
        None => name.to_owned(),
    };
    clip(&title, 140)
}

#[derive(Default)]
struct Builder {
    events: Vec<AgentEvent>,
    open_turn: bool,
}

impl Builder {
    fn enough(&self) -> bool {
        self.events.len() > MAX_EVENTS
            && self
                .events
                .iter()
                .any(|event| matches!(event, AgentEvent::UserMessage(_)))
    }

    fn user(&mut self, text: &str) {
        let Some(text) = user_text(text) else {
            return;
        };
        if self.open_turn {
            self.events.push(AgentEvent::TurnEnded(StopReason::EndTurn));
        }
        self.events.push(AgentEvent::UserMessage(text));
        self.open_turn = true;
    }

    fn assistant(&mut self, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let text = if matches!(self.events.last(), Some(AgentEvent::TextDelta(_))) {
            format!("\n\n{text}")
        } else {
            text.to_owned()
        };
        self.events.push(AgentEvent::TextDelta(text));
    }

    fn thought(&mut self, text: &str) {
        let text = text.replace("**", "");
        let text = text.trim();
        if !text.is_empty() {
            self.events
                .push(AgentEvent::ThoughtDelta(clip(text, MAX_OUTPUT)));
        }
    }

    fn tool(&mut self, id: &str, name: &str, input: &Value) {
        self.events.push(AgentEvent::ToolCall(ToolCall {
            id: ToolCallId::new(id),
            kind: tool_kind(name),
            title: tool_title(name, input),
            status: ToolStatus::Completed,
            content: Vec::new(),
        }));
    }

    fn output(&mut self, id: &str, output: &str) {
        let output = output.trim();
        if output.is_empty() {
            return;
        }
        self.output_clipped(id, clip(output, MAX_OUTPUT));
    }

    fn output_clipped(&mut self, id: &str, output: String) {
        if output.is_empty() {
            return;
        }
        self.events.push(AgentEvent::ToolUpdate(ToolUpdate {
            id: ToolCallId::new(id),
            status: None,
            title: None,
            content: Some(vec![ToolContent::Text(output)]),
        }));
    }

    fn finish(mut self) -> Vec<AgentEvent> {
        if self.open_turn {
            self.events.push(AgentEvent::TurnEnded(StopReason::EndTurn));
        }
        if self.events.len() > MAX_EVENTS {
            let from = self.events.len() - MAX_EVENTS;
            let start = self.events[from..]
                .iter()
                .position(|event| matches!(event, AgentEvent::UserMessage(_)))
                .map_or(from, |offset| from + offset);
            self.events.drain(..start);
        }
        self.events
    }

    fn finish_unbounded(mut self) -> Vec<AgentEvent> {
        if self.open_turn {
            self.events.push(AgentEvent::TurnEnded(StopReason::EndTurn));
        }
        self.events
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn light_stripping_handles_output_only_claude_tool_results() {
        let line = br#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"output"}]}}"#;
        let stripped = strip_light_outputs(line).unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&stripped).unwrap();
        assert_eq!(parsed["message"]["content"][0]["content"], "");

        let sibling = br#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"output"},{"type":"text","text":"visible"}]}}"#;
        assert!(strip_light_outputs(sibling).is_none());
        let assistant = br#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_result","content":"output"}]}}"#;
        assert!(strip_light_outputs(assistant).is_none());

        let multiple = br#"{"type":"user","message":{"content":[{"type":"tool_result","content":"one"},{"type":"tool_result","content":"two"}]}}"#;
        let stripped = strip_light_outputs(multiple).unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&stripped).unwrap();
        assert_eq!(parsed["message"]["content"][0]["content"], "");
        assert_eq!(parsed["message"]["content"][1]["content"], "");

        let reordered =
            br#"{"message":{"content":[{"type":"tool_result","content":"output"}]},"type":"user"}"#;
        assert!(strip_light_outputs(reordered).is_some());
        let content_before_type =
            br#"{"type":"user","message":{"content":[{"content":"output","type":"tool_result"}]}}"#;
        assert!(strip_light_outputs(content_before_type).is_none());
        let escaped_key = br#"{"type":"user","message":{"content":[{"\u0074ype":"tool_result","content":"output"}]}}"#;
        assert!(strip_light_outputs(escaped_key).is_none());
    }

    use super::*;

    #[test]
    fn clipped_text_keeps_decomposed_accents_with_their_letter() {
        assert_eq!(clip("abce\u{301}xyz", 4), "abce\u{301}…");
        assert_eq!(clip("abce\u{301}", 4), "abce\u{301}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_project_identity_uses_one_unicode_form() {
        let temp = tempfile::tempdir().unwrap();
        let nfc = temp.path().join("hyperlattice-\u{00e9}");
        let nfd = temp.path().join("hyperlattice-e\u{0301}");
        std::fs::create_dir(&nfc).unwrap();
        assert_eq!(project_id(&nfc), project_id(&nfd));

        let missing_nfc = temp.path().join("missing-\u{00e9}");
        let missing_nfd = temp.path().join("missing-e\u{0301}");
        assert_eq!(project_id(&missing_nfc), project_id(&missing_nfd));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_project_identity_uses_disk_casing() {
        let temp = tempfile::tempdir().unwrap();
        let exact = temp.path().join("CaSeProject");
        std::fs::create_dir(&exact).unwrap();
        let folded = temp.path().join("caseproject");
        assert_eq!(project_id(&exact), project_id(&folded));

        let nested = exact.join("NestedDir");
        std::fs::create_dir(&nested).unwrap();
        assert_eq!(project_id(&nested), project_id(&exact.join("nesteddir")));

        let sharp_s = temp.path().join("Stra\u{00df}e");
        std::fs::create_dir(&sharp_s).unwrap();
        assert_eq!(
            project_id(&sharp_s),
            project_id(&temp.path().join("strasse"))
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_disk_spelling_unifies_symlinked_project_paths() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("TargetProject");
        std::fs::create_dir(&target).unwrap();
        let link = temp.path().join("LinkedProject");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        assert_eq!(project_id(&target), project_id(&link));
        assert_eq!(
            crate::paths::disk_spelling_path(&link).as_ref(),
            target.canonicalize().unwrap().as_path()
        );
    }

    #[test]
    fn oversized_history_lines_are_skipped() {
        let mut data = vec![b'x'; MAX_HISTORY_LINE_BYTES + 8];
        data.extend_from_slice(b"\n{\"response_item\":{}}\n");
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), data).unwrap();
        let mut entries = lines::<Value>(file.path(), &["\"response_item\""]).unwrap();
        assert!(entries.next().is_some());
        assert!(entries.next().is_none());
    }

    #[test]
    fn a_tail_without_a_turn_start_is_not_enough() {
        let mut builder = Builder::default();
        for _ in 0..=MAX_EVENTS {
            builder.assistant("answer");
        }
        assert!(!builder.enough());
        builder.user("question");
        assert!(builder.enough());
    }

    #[test]
    fn injected_context_is_not_a_user_message() {
        assert_eq!(
            user_text("<environment_context>\n  <cwd>x</cwd>\n</environment_context>"),
            None
        );
        assert_eq!(
            user_text("# AGENTS.md instructions for C:\\code\n\n<INSTRUCTIONS>"),
            None
        );
        assert_eq!(
            user_text(
                "<t3_code_instructions>mode</t3_code_instructions>\n<user_request>\nfix the bug\n</user_request>"
            ),
            Some("fix the bug".into())
        );
        assert_eq!(
            user_text("<command-name>/clear</command-name>\n  add retry"),
            Some("add retry".into())
        );
        assert_eq!(
            user_text("plain <b>question</b>"),
            Some("plain <b>question</b>".into())
        );
    }

    #[test]
    fn parallel_scans_preserve_the_recency_order() {
        let dir = tempfile::tempdir().unwrap();
        let day = dir.path().join("sessions/2026/01/01");
        std::fs::create_dir_all(&day).unwrap();
        for index in 0..12 {
            std::fs::write(
                day.join(format!("rollout-2026-01-01T00-00-{index:02}.jsonl")),
                format!(
                    "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"s{index}\",\"cwd\":\"/code/api\"}}}}\n{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":\"question {index}\"}}}}"
                ),
            )
            .unwrap();
        }
        let stores = Stores {
            codex: vec![(
                AccountRef::from_slot(AccountSlot::CodexMain),
                dir.path().to_path_buf(),
            )],
            claude: Vec::new(),
            devin: None,
            cursor: None,
        };
        let found = scan(&stores);
        assert_eq!(found.len(), 12);
        assert_eq!(found[0].native_id, "s11");
        assert_eq!(found[11].native_id, "s0");
    }

    #[test]
    fn cached_scans_invalidate_when_a_log_is_appended() {
        let dir = tempfile::tempdir().unwrap();
        let day = dir.path().join("sessions/2026/01/01");
        std::fs::create_dir_all(&day).unwrap();
        let log = day.join("rollout-2026-01-01T00-00-00.jsonl");
        std::fs::write(
            &log,
            r#"{"type":"session_meta","payload":{"id":"s0","cwd":"/code/api"}}
"#,
        )
        .unwrap();
        let stores = Stores {
            codex: vec![(
                AccountRef::from_slot(AccountSlot::CodexMain),
                dir.path().to_path_buf(),
            )],
            claude: Vec::new(),
            devin: None,
            cursor: None,
        };
        let cache = dir.path().join("cache");
        let first = scan_cached(&stores, &cache);
        assert_eq!(first[0].title, "Codex session");
        let second = scan_cached(&stores, &cache);
        assert_eq!(second, first);

        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        file.write_all(
            br#"{"type":"response_item","payload":{"type":"message","role":"user","content":"updated question"}}
"#,
        )
        .unwrap();
        drop(file);
        let updated = scan_cached(&stores, &cache);
        assert_eq!(updated[0].title, "updated question");
    }

    #[test]
    fn cached_codex_headers_still_use_the_current_thread_index() {
        let dir = tempfile::tempdir().unwrap();
        let day = dir.path().join("sessions/2026/01/01");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(
            day.join("rollout-2026-01-01T00-00-00.jsonl"),
            r#"{"type":"session_meta","payload":{"id":"s0","cwd":"/code/api"}}
{"type":"response_item","payload":{"type":"message","role":"user","content":"first question"}}
"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("session_index.jsonl"),
            r#"{"id":"s0","thread_name":"Original name"}"#,
        )
        .unwrap();
        let stores = Stores {
            codex: vec![(
                AccountRef::from_slot(AccountSlot::CodexMain),
                dir.path().to_path_buf(),
            )],
            claude: Vec::new(),
            devin: None,
            cursor: None,
        };
        let cache = dir.path().join("cache");
        assert_eq!(scan_cached(&stores, &cache)[0].title, "Original name");
        std::fs::write(
            dir.path().join("session_index.jsonl"),
            r#"{"id":"s0","thread_name":"Renamed chat"}"#,
        )
        .unwrap();
        assert_eq!(scan_cached(&stores, &cache)[0].title, "Renamed chat");
    }

    #[test]
    fn scans_include_logs_modified_before_the_unix_epoch() {
        let dir = tempfile::tempdir().unwrap();
        let day = dir.path().join("sessions/2026/01/01");
        std::fs::create_dir_all(&day).unwrap();
        let path = day.join("rollout-2026-01-01T00-00-00.jsonl");
        std::fs::write(
            &path,
            r#"{"type":"session_meta","payload":{"id":"s0","cwd":"/code/api"}}
"#,
        )
        .unwrap();
        let file = std::fs::File::open(&path).unwrap();
        file.set_modified(std::time::UNIX_EPOCH - std::time::Duration::new(60, 500_000_000))
            .unwrap();
        drop(file);
        let stores = Stores {
            codex: vec![(
                AccountRef::from_slot(AccountSlot::CodexMain),
                dir.path().to_path_buf(),
            )],
            claude: Vec::new(),
            devin: None,
            cursor: None,
        };
        let found = scan(&stores);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].updated_at.timestamp(), -61);
        assert_eq!(found[0].updated_at.timestamp_subsec_nanos(), 500_000_000);
    }

    #[test]
    fn devin_scan_keys_include_write_ahead_logs() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sessions.db");
        std::fs::write(&db, "main").unwrap();
        let stores = Stores {
            codex: Vec::new(),
            claude: Vec::new(),
            devin: Some((AccountRef::from_slot(AccountSlot::DevinMain), db.clone())),
            cursor: None,
        };
        let before = scan_key(&stores);
        std::fs::write(dir.path().join("sessions.db-wal"), "committed chat").unwrap();
        assert_ne!(scan_key(&stores), before);
    }

    #[test]
    fn cached_event_headers_validate_file_fingerprints() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        std::fs::write(&transcript, "first").unwrap();
        let source = Source::Codex(transcript.clone());
        let cache_dir = dir.path().join("cache");
        std::fs::create_dir(&cache_dir).unwrap();
        let fingerprint = FileFingerprint::at(&transcript).unwrap();
        let bytes = bincode::serialize(&CachedEvents {
            len: fingerprint.len,
            modified_secs: fingerprint.modified_secs,
            modified_nanos: fingerprint.modified_nanos,
            events: Vec::new(),
        })
        .unwrap();
        std::fs::write(
            cache_dir.join(event_cache_key("codex", &transcript, true)),
            bytes,
        )
        .unwrap();
        assert!(cached_events_fresh(&source, &cache_dir, true));
        std::fs::write(&transcript, "first and second").unwrap();
        assert!(!cached_events_fresh(&source, &cache_dir, true));
    }

    #[test]
    fn folded_count_cache_matches_direct_event_matching() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        std::fs::write(
            &transcript,
            concat!(
                r#"{"type":"session_meta","payload":{"id":"s0","cwd":"/code/api"}}
"#,
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Résumé parser retry"}]}}
"#,
                r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"fixed the parser"}]}}
"#
            ),
        )
        .unwrap();
        let source = Source::Codex(transcript);
        let events = load(&source).unwrap();
        assert!(!events.is_empty());
        for query in [
            "PARSER",
            "résumé parser",
            "resume parser",
            "\u{301}",
            "missing token",
        ] {
            assert_eq!(
                count_matches_cached(&source, dir.path(), query, None).unwrap(),
                events
                    .iter()
                    .filter(|event| hl_core::event_matches_search(event, query))
                    .count(),
                "{query}"
            );
            assert_eq!(
                count_matches_cached(&source, dir.path(), query, None).unwrap(),
                events
                    .iter()
                    .filter(|event| hl_core::event_matches_search(event, query))
                    .count(),
                "{query} cached"
            );
        }
    }

    #[test]
    fn search_filter_never_rules_out_present_ngrams() {
        let mut filter = [0; SEARCH_FILTER_BYTES];
        search_filter_add(&mut filter, b"unicode \xc3\xa9 parser");
        for needle in [
            b"u".as_slice(),
            b"pa".as_slice(),
            b"parser".as_slice(),
            b"\xc3\xa9".as_slice(),
        ] {
            assert!(!search_filter_rules_out(&filter, needle));
        }
        assert!(search_filter_rules_out(&filter, b"definitely absent"));
    }

    #[test]
    fn ascii_prefilter_matches_case_insensitively_and_rejects_absent_terms() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            file.path(),
            br#"{"text":"Retry Backoff works"}
"#,
        )
        .unwrap();
        assert_eq!(ascii_file_may_contain(file.path(), "retry"), Some(true));
        assert_eq!(ascii_file_may_contain(file.path(), "missing"), Some(false));
        assert_eq!(ascii_file_may_contain(file.path(), "retry backoff"), None);
    }

    #[test]
    fn ascii_prefilter_checks_matches_and_escapes_across_chunk_boundaries() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut data = vec![b'a'; 128 * 1024 - 2];
        data.extend_from_slice(b"Rest");
        std::fs::write(file.path(), data).unwrap();
        assert_eq!(ascii_file_may_contain(file.path(), "rest"), Some(true));

        let mut data = vec![b'a'; 128 * 1024 - 1];
        data.extend_from_slice(b"\\u0041");
        std::fs::write(file.path(), data).unwrap();
        assert_eq!(ascii_file_may_contain(file.path(), "zz"), None);
    }

    #[test]
    fn ascii_prefilter_falls_back_when_formatting_can_change_adjacency() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            file.path(),
            br#"{"text":"tok**en"}
"#,
        )
        .unwrap();
        assert_eq!(ascii_file_may_contain(file.path(), "token"), Some(true));
        assert_eq!(ascii_file_may_contain(file.path(), "shell  echo"), None);

        std::fs::write(
            file.path(),
            br#"{"text":"to<foo>discarded</foo>ken"}
"#,
        )
        .unwrap();
        assert_eq!(ascii_file_may_contain(file.path(), "token"), None);
    }

    #[test]
    fn collapsed_markdown_bold_still_matches_history_search() {
        let directory = tempfile::tempdir().unwrap();
        let transcript = directory.path().join("chat.jsonl");
        std::fs::write(
            &transcript,
            br#"{"type":"response_item","payload":{"type":"reasoning","summary":[{"type":"summary_text","text":"tok**en"}]}}
"#,
        )
        .unwrap();
        assert_eq!(
            count_matches_cached(&Source::Codex(transcript), directory.path(), "token", None,),
            Ok(1)
        );
    }

    #[test]
    fn ascii_prefilter_falls_back_for_unicode_content_or_escapes() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "{\"text\":\"é\"}\n").unwrap();
        assert_eq!(ascii_file_may_contain(file.path(), "e"), None);
        std::fs::write(file.path(), "{\"text\":\"\\u0041\"}\n").unwrap();
        assert_eq!(ascii_file_may_contain(file.path(), "zz"), None);
    }

    #[test]
    fn tail_values_reads_complete_records_backwards_in_file_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.jsonl");
        let mut lines = Vec::new();
        for index in 0..30 {
            lines.push(format!("{{\"marker\":\"yes\",\"index\":{index}}}"));
        }
        std::fs::write(&path, format!("{}\n", lines.join("\n"))).unwrap();
        let values = tail_values::<Value>(&path, &["\"marker\""], None)
            .unwrap()
            .unwrap();
        let indexes: Vec<_> = values.iter().map(|value| value["index"].as_u64()).collect();
        assert_eq!(indexes, (0..30).map(Some).collect::<Vec<_>>());
    }

    #[test]
    fn tail_values_crosses_a_long_record_without_losing_later_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.jsonl");
        let long_record = format!("{{\"noise\":\"{}\"}}", "x".repeat(10_000));
        let text = format!(
            "{{\"marker\":\"yes\",\"index\":1}}\n{long_record}\n{{\"marker\":\"yes\",\"index\":2}}\n"
        );
        std::fs::write(&path, text).unwrap();
        let values = tail_values::<Value>(&path, &["\"marker\""], None)
            .unwrap()
            .unwrap();
        let indexes: Vec<_> = values.iter().map(|value| value["index"].as_u64()).collect();
        assert_eq!(indexes, [Some(1), Some(2)]);
    }

    #[test]
    fn tool_titles_read_object_and_encoded_arguments() {
        assert_eq!(
            tool_title(
                "shell",
                &serde_json::json!({"command":"echo hi","extra":"ignored"})
            ),
            "shell  echo hi"
        );
        let encoded = serde_json::to_string(
            &serde_json::json!({"command":["echo","hi"],"extra":"x".repeat(2048)}),
        )
        .unwrap();
        assert_eq!(
            tool_title("shell", &Value::String(encoded)),
            "shell  echo hi"
        );
        let positional =
            serde_json::to_string(&serde_json::json!(["a", "b", "c", "d", "e", "f", "g", "h"]))
                .unwrap();
        assert_eq!(tool_title("shell", &Value::String(positional)), "shell");
        assert_eq!(
            tool_title("shell", &Value::String("not json".into())),
            "shell  not json"
        );
        assert_eq!(
            tool_title("shell", &Value::String("\"inner\"".into())),
            "shell  inner"
        );
    }

    #[test]
    fn ids_are_stable_and_scoped_to_the_account() {
        use hl_core::AccountSlot;
        assert_eq!(
            session_id(AccountSlot::CodexMain.slug(), "abc"),
            session_id(AccountSlot::CodexMain.slug(), "abc")
        );
        assert_ne!(
            session_id(AccountSlot::CodexMain.slug(), "abc"),
            session_id(AccountSlot::CodexAlt.slug(), "abc")
        );
        if cfg!(windows) {
            assert_eq!(
                project_id(Path::new("C:\\Code\\Api\\")),
                project_id(Path::new("c:/code/api"))
            );
        }
    }

    #[test]
    fn the_header_stops_before_a_line_that_is_not_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.jsonl");
        std::fs::write(&path, b"first\r\nsecond\n\xffbad\nafter\n").unwrap();
        let mut seen = Vec::new();
        scan_header(&path, |line| {
            seen.push(line.trim_end().to_owned());
            true
        });
        assert_eq!(seen, ["first", "second"]);
    }

    #[test]
    fn the_header_keeps_a_valid_record_that_reaches_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.jsonl");
        let prefix = "{\"cwd\":\"";
        let suffix = "\"}";
        let padding = "x".repeat(HEADER_BYTES as usize - prefix.len() - suffix.len());
        let record = format!("{prefix}{padding}{suffix}");
        assert_eq!(record.len(), HEADER_BYTES as usize);
        std::fs::write(&path, record).unwrap();
        let mut length = 0;
        scan_header(&path, |line| {
            length += line.len();
            true
        });
        assert_eq!(length, HEADER_BYTES as usize);
    }

    #[test]
    fn a_long_history_keeps_the_latest_turns_from_a_user_message() {
        let mut builder = Builder::default();
        for turn in 0..1000 {
            builder.user(&format!("question {turn}"));
            builder.assistant("answer");
        }
        let events = builder.finish();
        assert!(events.len() <= MAX_EVENTS);
        assert!(matches!(&events[0], AgentEvent::UserMessage(text) if text == "question 600"));
        assert!(matches!(events.last(), Some(AgentEvent::TurnEnded(_))));
    }

    #[test]
    fn streamed_search_cache_matching_crosses_chunk_boundaries() {
        let mut bytes = vec![b'a'; 64 * 1024 + 137];
        let needle = b"needle-across-chunks";
        let start = 64 * 1024 - 5;
        bytes[start..start + needle.len()].copy_from_slice(needle);
        let mut cursor = std::io::Cursor::new(&bytes);
        assert_eq!(
            stream_contains(&mut cursor, bytes.len(), needle),
            Some(true)
        );
        assert_eq!(cursor.position(), bytes.len() as u64);

        let mut cursor = std::io::Cursor::new(&bytes);
        assert_eq!(
            stream_contains(&mut cursor, bytes.len(), b"absent-token"),
            Some(false)
        );
        assert_eq!(cursor.position(), bytes.len() as u64);

        let mut cursor = std::io::Cursor::new(&bytes[..1024]);
        assert_eq!(stream_contains(&mut cursor, bytes.len(), needle), None);
    }

    #[test]
    fn streamed_search_cache_skips_impossible_needles() {
        let bytes = vec![b'x'; 128];
        let needle = vec![b'y'; 4096];
        let mut cursor = std::io::Cursor::new(&bytes);
        assert_eq!(
            stream_contains(&mut cursor, bytes.len(), &needle),
            Some(false)
        );
        assert_eq!(cursor.position(), bytes.len() as u64);
    }

    #[test]
    fn cached_history_search_includes_early_turns_in_long_transcripts() {
        let directory = tempfile::tempdir().unwrap();
        let transcript = directory.path().join("rollout.jsonl");
        let mut text = String::new();
        for turn in 0..1300 {
            text.push_str(&format!(
                "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"question {turn:04}\"}}]}}}}\n{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"answer {turn:04}\"}}]}}}}\n"
            ));
        }
        std::fs::write(&transcript, text).unwrap();
        assert_eq!(
            count_matches_cached(
                &Source::Codex(transcript),
                directory.path(),
                "question 0005",
                None,
            ),
            Ok(1)
        );
    }
}

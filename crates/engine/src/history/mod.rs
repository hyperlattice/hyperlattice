pub mod activity;
mod claude;
mod codex;
mod cursor;
mod devin;
mod pi;
pub mod search;

use chrono::{DateTime, Utc};
use hl_core::{
    AccountId, AccountSlot, AgentEvent, HistoryCursor, ProjectId, ProviderId, SessionId,
    StopReason, ToolCall, ToolCallId, ToolContent, ToolKind, ToolStatus, ToolUpdate,
    append_event_search_text, event_matches_search, fold_search_text,
};
use rayon::prelude::*;
use serde::de::value::MapAccessDeserializer;
use serde::de::{Deserialize, DeserializeOwned, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const PER_STORE: usize = 200;
const MAX_EVENTS: usize = 300;
const MAX_OUTPUT: usize = 4000;
const HEADER_BYTES: u64 = 2 * 1024 * 1024;
#[cfg(not(test))]
const LOAD_TAIL_BYTES: u64 = 64 * 1024 * 1024;
#[cfg(test)]
const LOAD_TAIL_BYTES: u64 = 512 * 1024;
#[cfg(not(test))]
const LOAD_TAIL_MIN_BYTES: u64 = 1024 * 1024;
#[cfg(test)]
const LOAD_TAIL_MIN_BYTES: u64 = 64 * 1024;
const LOAD_TAIL_RECORDS: usize = MAX_EVENTS + MAX_EVENTS / 2;
const MAX_HISTORY_LINE_BYTES: usize = 16 * 1024 * 1024;
#[cfg(not(test))]
const TAIL_CHUNK: usize = 64 * 1024;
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
    Pi(PathBuf),
}

#[derive(Clone, Debug, Default)]
pub struct Stores {
    pub codex: Vec<(AccountRef, PathBuf)>,
    pub claude: Vec<(AccountRef, PathBuf)>,
    pub devin: Option<(AccountRef, PathBuf)>,
    pub cursor: Option<(AccountRef, PathBuf)>,
    pub pi: Option<(AccountRef, PathBuf)>,
}

impl Stores {
    /// The session stores of every signed-in account on this machine.
    pub fn discover(profiles: &crate::accounts::Profiles) -> Self {
        let mut stores = Self::default();
        for record in profiles.accounts() {
            let (list, home) = match record.provider {
                ProviderId::Codex => (&mut stores.codex, profiles.codex_store(record.id)),
                ProviderId::Claude => (&mut stores.claude, profiles.claude_store(record.id)),
                ProviderId::Devin | ProviderId::Cursor | ProviderId::Pi => continue,
            };
            if let Some(home) = home
                && !list
                    .iter()
                    .any(|(_, known)| normalize(known) == normalize(&home))
            {
                let account = AccountRef {
                    id: record.id,
                    provider: record.provider,
                    slug: record.slug.clone(),
                };
                list.push((account, home));
            }
        }
        if profiles.adopt {
            stores.devin = Self::default_devin_db()
                .map(|db| (AccountRef::from_slot(AccountSlot::DevinMain), db));
            stores.cursor = Self::default_cursor_acp_dir()
                .map(|dir| (AccountRef::from_slot(AccountSlot::CursorMain), dir));
            stores.pi = std::env::var_os("PI_CODING_AGENT_DIR")
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from)
                .or_else(|| dirs::home_dir().map(|home| home.join(".pi").join("agent")))
                .map(|dir| {
                    (
                        AccountRef::from_slot(AccountSlot::PiMain),
                        dir.join("sessions"),
                    )
                });
        }
        stores
    }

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

pub fn legacy_project_id(cwd: &Path) -> ProjectId {
    ProjectId::from_u128(hash(&format!("project:{}", legacy_normalize(cwd))))
}

fn normalize(path: &Path) -> String {
    hl_core::paths::identity_text(path)
}

fn legacy_normalize(path: &Path) -> String {
    let text = path.to_string_lossy();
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
    // Keep at most eight concurrent header reads, reusing the workers across scans.
    items
        .par_chunks(items.len().div_ceil(8))
        .flat_map_iter(|chunk| chunk.iter().filter_map(&filter))
        .collect()
}

fn scan_cache_read(cache: &Path) -> Option<Vec<Found>> {
    std::fs::read_to_string(cache)
        .ok()
        .and_then(|text| serde_json::from_str::<Vec<Found>>(&text).ok())
}

pub fn scan_cached(stores: &Stores, cache_dir: &Path) -> Vec<Found> {
    let plan = ScanPlan::new(stores);
    let cache = cache_dir.join(format!("{}.json", plan.key()));
    if let Some(found) = scan_cache_read(&cache) {
        return found;
    }

    let headers = HeaderScanCache::load(cache_dir);
    let found = plan.read(Some(&headers));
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
    Pi {
        id: String,
        cwd: PathBuf,
        title: String,
    },
    Codex {
        id: String,
        cwd: PathBuf,
        title: Option<String>,
    },
    Claude {
        cwd: PathBuf,
        title: Option<String>,
        #[serde(default)]
        titles: Option<claude::Titles>,
    },
}

/// Where a header scan ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HeaderEnd {
    offset: u64,
    /// Nothing after `offset` can change the header.
    done: bool,
}

/// The part of a log that gave a cached header. Session logs only grow, so a log that still
/// starts with this part needs no second read of it.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct HeaderPrefix {
    offset: u64,
    done: bool,
    head_hash: u64,
    boundary_hash: u64,
}

impl HeaderPrefix {
    fn new(path: &Path, end: HeaderEnd) -> Option<Self> {
        let (head_hash, boundary_hash) = source_hashes(path, end.offset)?;
        Some(Self {
            offset: end.offset,
            done: end.done,
            head_hash,
            boundary_hash,
        })
    }

    fn matches(&self, path: &Path) -> bool {
        source_hashes(path, self.offset) == Some((self.head_hash, self.boundary_hash))
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct CachedHeaderEntry {
    fingerprint: FileFingerprint,
    header: CachedHeader,
    #[serde(default)]
    prefix: Option<HeaderPrefix>,
    /// Whether this scan asked for the log.
    #[serde(skip)]
    used: bool,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct HeaderScanCacheFile {
    entries: BTreeMap<String, CachedHeaderEntry>,
    #[serde(skip)]
    changed: bool,
}

impl HeaderScanCacheFile {
    /// Removes the logs that this scan did not list, oldest first. The listed ones all stay,
    /// because removing one means reading its header again in the next scan.
    fn trim(&mut self, limit: usize) {
        let surplus = self.entries.len().saturating_sub(limit);
        if surplus == 0 {
            return;
        }
        let mut unused: Vec<_> = self
            .entries
            .iter()
            .filter(|(_, entry)| !entry.used)
            .map(|(key, entry)| (entry.fingerprint.modified_key(), key.clone()))
            .collect();
        unused.sort_unstable();
        for (_, key) in unused.into_iter().take(surplus) {
            self.entries.remove(&key);
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct HeaderScanCache {
    file: Mutex<HeaderScanCacheFile>,
}

impl HeaderScanCache {
    const FILE_NAME: &'static str = "headers-v2.json";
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
        if !file.changed {
            return;
        }
        file.trim(Self::ENTRY_LIMIT);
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

    /// The header of a log. `read` gets the header of the log's unchanged first part and the
    /// place to go on from, if they are known.
    fn header(
        cache: Option<&Self>,
        key: String,
        path: &Path,
        fingerprint: FileFingerprint,
        read: impl FnOnce(Option<(CachedHeader, u64)>) -> Option<(CachedHeader, Option<HeaderEnd>)>,
    ) -> Option<CachedHeader> {
        let Some(cache) = cache else {
            return read(None).map(|(header, _)| header);
        };
        let known = cache.get(&key);
        let (header, prefix) = match known {
            Some(entry) if entry.fingerprint == fingerprint => return Some(entry.header),
            Some(CachedHeaderEntry {
                fingerprint: before,
                header,
                prefix: Some(prefix),
                ..
            }) if fingerprint.len > before.len && prefix.matches(path) => {
                if prefix.done {
                    (header, Some(prefix))
                } else {
                    let (header, end) = read(Some((header, prefix.offset)))?;
                    (header, end.and_then(|end| HeaderPrefix::new(path, end)))
                }
            }
            _ => {
                let (header, end) = read(None)?;
                (header, end.and_then(|end| HeaderPrefix::new(path, end)))
            }
        };
        cache.insert(
            key,
            CachedHeaderEntry {
                fingerprint,
                header: header.clone(),
                prefix,
                used: true,
            },
        );
        Some(header)
    }

    fn get(&self, key: &str) -> Option<CachedHeaderEntry> {
        let mut file = self
            .file
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = file.entries.get_mut(key)?;
        entry.used = true;
        Some(entry.clone())
    }

    fn insert(&self, key: String, entry: CachedHeaderEntry) {
        let mut file = self
            .file
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        file.entries.insert(key, entry);
        file.changed = true;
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

type SessionFile = (FileFingerprint, PathBuf);

/// Codex orders sessions by rollout name. Claude and Pi order them by modification time.
/// Select before parsing and keep the same candidates for the cache key and header reads.
fn keep_recent<T>(files: &mut Vec<T>, compare: impl Fn(&T, &T) -> std::cmp::Ordering) {
    if files.len() > PER_STORE {
        files.select_nth_unstable_by(PER_STORE, &compare);
        files.truncate(PER_STORE);
    }
    files.sort_unstable_by(compare);
}

fn fingerprint_logs(paths: Vec<PathBuf>) -> Vec<SessionFile> {
    let stamp = |path: PathBuf| Some((FileFingerprint::at(&path)?, path));
    if paths.len() < 512 {
        paths.into_iter().filter_map(stamp).collect()
    } else {
        paths.into_par_iter().filter_map(stamp).collect()
    }
}

fn recently_modified(paths: Vec<PathBuf>) -> Vec<SessionFile> {
    let mut files = fingerprint_logs(paths);
    keep_recent(&mut files, |(a, left), (b, right)| {
        b.modified_key()
            .cmp(&a.modified_key())
            .then_with(|| left.cmp(right))
    });
    files
}

struct SessionLogs<'a> {
    account: &'a AccountRef,
    home: &'a Path,
    files: Vec<SessionFile>,
}

impl<'a> SessionLogs<'a> {
    fn new(
        (account, home): &'a (AccountRef, PathBuf),
        list: fn(&Path) -> Vec<SessionFile>,
    ) -> Self {
        Self {
            account,
            home,
            files: list(home),
        }
    }

    fn write_key(&self, key: &mut String, provider: &str) {
        writeln!(
            key,
            "{provider}:{}:{}",
            self.account.id,
            self.home.display()
        )
        .unwrap();
        for (stamp, path) in &self.files {
            write_fingerprint(key, path, Some(*stamp));
        }
    }
}

struct ScanPlan<'a> {
    codex: Vec<SessionLogs<'a>>,
    claude: Vec<SessionLogs<'a>>,
    devin: Option<&'a (AccountRef, PathBuf)>,
    cursor: Option<&'a (AccountRef, PathBuf)>,
    pi: Option<SessionLogs<'a>>,
}

impl<'a> ScanPlan<'a> {
    fn new(stores: &'a Stores) -> Self {
        Self {
            codex: stores
                .codex
                .iter()
                .map(|store| SessionLogs::new(store, codex::files))
                .collect(),
            claude: stores
                .claude
                .iter()
                .map(|store| SessionLogs::new(store, claude::files))
                .collect(),
            devin: stores.devin.as_ref(),
            cursor: stores.cursor.as_ref(),
            pi: stores
                .pi
                .as_ref()
                .map(|store| SessionLogs::new(store, pi::files)),
        }
    }

    fn key(&self) -> String {
        let mut key = String::from("scan-v4\0");
        for logs in &self.codex {
            logs.write_key(&mut key, "codex");
            let index = logs.home.join("session_index.jsonl");
            write_fingerprint(&mut key, &index, FileFingerprint::at(&index));
        }
        for logs in &self.claude {
            logs.write_key(&mut key, "claude");
        }
        if let Some((account, db)) = self.devin {
            writeln!(key, "devin:{}:{}", account.id, db.display()).unwrap();
            write_fingerprint(&mut key, db, FileFingerprint::at(db));
            let mut wal = db.as_os_str().to_os_string();
            wal.push("-wal");
            let wal = PathBuf::from(wal);
            write_fingerprint(&mut key, &wal, FileFingerprint::at(&wal));
        }
        if let Some(logs) = &self.pi {
            logs.write_key(&mut key, "pi");
        }
        let mut hash = Sha256::new();
        hash.update(key);
        if let Some((account, dir)) = self.cursor {
            hash.update(format!("cursor:{}:{}\n", account.id, dir.display()));
            let mut files = Vec::new();
            collect_fingerprint_tree(dir, 0, 1, &mut files, &|name| {
                matches!(name, "meta.json" | "store.db" | "store.db-wal")
            });
            files.sort_unstable();
            if files.len() < 512 {
                hash.update(fingerprint_chunk(&files));
            } else {
                let chunks: Vec<_> = files.par_chunks(256).map(fingerprint_chunk).collect();
                for chunk in chunks {
                    hash.update(chunk);
                }
            }
        }
        hex_bytes(&hash.finalize())
    }

    fn read(&self, cache: Option<&HeaderScanCache>) -> Vec<Found> {
        let mut found = Vec::new();
        for logs in &self.codex {
            found.extend(codex::scan(logs, cache));
        }
        for logs in &self.claude {
            found.extend(claude::scan(logs, cache));
        }
        if let Some((account, db)) = self.devin {
            found.extend(devin::scan(account, db, PER_STORE));
        }
        if let Some((account, dir)) = self.cursor {
            found.extend(cursor::scan(account, dir, PER_STORE));
        }
        if let Some(logs) = &self.pi {
            found.extend(pi::scan(logs, cache));
        }
        found
    }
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
    for entry in entries.flatten() {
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
        write_fingerprint(&mut out, path, FileFingerprint::at(path));
    }
    out
}

fn write_fingerprint(out: &mut String, path: &Path, stamp: Option<FileFingerprint>) {
    let Some(fingerprint) = stamp else {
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
    ScanPlan::new(stores).read(None)
}

pub fn load(source: &Source) -> Result<Vec<AgentEvent>, String> {
    let builder = match source {
        Source::Codex(path) => codex::load(path)?,
        Source::Claude(path) => claude::load(path)?,
        Source::Pi(path) => pi::load(path, true)?,
        Source::Devin { db, id } => devin::load(db, id)?,
        Source::Cursor { db, id } => cursor::load(db, id)?,
    };
    Ok(builder.finish())
}

pub fn load_without_tool_outputs(source: &Source) -> Result<Vec<AgentEvent>, String> {
    let builder = match source {
        Source::Codex(path) => codex::load_light(path)?,
        Source::Claude(path) => claude::load_light(path)?,
        Source::Pi(path) => pi::load(path, false)?,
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
        (Source::Pi(path), _) => pi::load(path, tool_content)?,
        (Source::Devin { db, id }, _) => devin::load(db, id)?,
        (Source::Cursor { db, id }, _) => cursor::load(db, id)?,
    };
    Ok(builder.finish_unbounded())
}

// History journals are append-only materializations of the immutable `AgentEvent`
// chain inferred from a provider transcript. `events.bin` contains length-prefixed
// bincode events after a fixed header; `index.bin` contains one `(offset, hash)`
// pair per event. The hash is chained with the previous event hash, so a cursor
// validates both its position and every preceding journal event. The header is
// written last when rebuilding and updated last when appending: bytes beyond
// `index_offset` are treated as crash debris and truncated before the next append.
// `parsed_offset` is always newline-aligned in the source transcript. When a
// bounded sync stops parsing early, `scan_complete` is false and terminal events
// inferred only for presentation are withheld until the source tail is scanned.
const JOURNAL_MAGIC: &[u8; 8] = b"HLJRN004";
const JOURNAL_HEADER_BYTES: usize = 128;
const JOURNAL_INDEX_ENTRY_BYTES: usize = 16;
const JOURNAL_SAMPLE_BYTES: u64 = 4096;
const JOURNAL_MAX_EVENT_BYTES: usize = 64 * 1024 * 1024;
const JOURNAL_MIN_RECORD_BYTES: u64 = 8;

#[derive(Clone, Copy, Debug)]
struct JournalHeader {
    parsed_offset: u64,
    event_count: u64,
    index_offset: u64,
    head_hash: u64,
    boundary_hash: u64,
    open_turn: bool,
    scan_complete: bool,
}

#[derive(Clone, Copy, Debug)]
struct JournalIndexEntry {
    offset: u64,
    hash: u64,
}

#[derive(Clone, Copy, Debug)]
struct JournalImage {
    header: JournalHeader,
}

struct JournalState {
    cache: PathBuf,
    image: JournalImage,
    appended_base: u64,
    appended: Vec<AgentEvent>,
}

// Newly written events are retained only for the bounded page being served;
// unbounded catch-ups must not defeat streaming memory bounds.
fn remember_appended_event(appended: &mut Vec<AgentEvent>, event: AgentEvent) {
    if appended.len() == JOURNAL_REPLAY_EVENTS {
        appended.drain(..1);
    }
    appended.push(event);
}

fn replay_appended_events(
    mut appended: Vec<AgentEvent>,
    appended_base: u64,
    start: u64,
    end: u64,
) -> Option<Vec<AgentEvent>> {
    let appended_end = appended_base.checked_add(appended.len() as u64)?;
    if start < appended_base || end < start || end > appended_end {
        return None;
    }
    let start_index = usize::try_from(start - appended_base).ok()?;
    let end_index = usize::try_from(end - appended_base).ok()?;
    appended.truncate(end_index);
    appended.drain(..start_index);
    Some(appended)
}

#[derive(Clone, Debug, PartialEq)]
pub struct HistoryPage {
    pub base_seq: u64,
    pub events: Vec<AgentEvent>,
    pub next_seq: u64,
    pub cursor_hash: u64,
    pub reset: bool,
    pub speculative_tail: bool,
    pub has_more: bool,
}

fn journal_events_path(cache: &Path) -> PathBuf {
    cache.join("events.bin")
}

fn journal_index_path(cache: &Path) -> PathBuf {
    cache.join("index.bin")
}

fn journal_u64(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(
        bytes[at..at + 8]
            .try_into()
            .expect("journal header fields are fixed width"),
    )
}

fn put_journal_u64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

const JOURNAL_HEADER_FIELDS_BYTES: usize = 64;
const JOURNAL_IO_BUFFER_BYTES: usize = 64 * 1024;
const JOURNAL_REPLAY_EVENTS: usize = MAX_EVENTS + 1;

fn encode_journal_header(header: JournalHeader) -> [u8; JOURNAL_HEADER_FIELDS_BYTES] {
    let mut bytes = [0; JOURNAL_HEADER_FIELDS_BYTES];
    bytes[..8].copy_from_slice(JOURNAL_MAGIC);
    put_journal_u64(&mut bytes, 8, header.parsed_offset);
    put_journal_u64(&mut bytes, 16, header.event_count);
    put_journal_u64(&mut bytes, 24, header.index_offset);
    put_journal_u64(&mut bytes, 32, header.head_hash);
    put_journal_u64(&mut bytes, 40, header.boundary_hash);
    bytes[48] = u8::from(header.open_turn) | (u8::from(header.scan_complete) << 1);
    bytes
}

fn decode_journal_header(bytes: &[u8; JOURNAL_HEADER_BYTES]) -> Option<JournalHeader> {
    if bytes[..8] != *JOURNAL_MAGIC {
        return None;
    }
    let flags = bytes[48];
    Some(JournalHeader {
        parsed_offset: journal_u64(bytes, 8),
        event_count: journal_u64(bytes, 16),
        index_offset: journal_u64(bytes, 24),
        head_hash: journal_u64(bytes, 32),
        boundary_hash: journal_u64(bytes, 40),
        open_turn: flags & 1 != 0,
        scan_complete: flags & 2 != 0,
    })
}

fn read_journal_image(cache: &Path) -> Option<JournalImage> {
    let events_path = journal_events_path(cache);
    let mut file = std::fs::File::open(events_path).ok()?;
    let file_len = file.metadata().ok()?.len();
    if file_len < JOURNAL_HEADER_BYTES as u64 {
        return None;
    }
    let mut header_bytes = [0; JOURNAL_HEADER_BYTES];
    file.read_exact(&mut header_bytes).ok()?;
    let header = decode_journal_header(&header_bytes)?;
    let minimum_events_len =
        JOURNAL_HEADER_BYTES as u64 + header.event_count.checked_mul(JOURNAL_MIN_RECORD_BYTES)?;
    let index_len = header
        .event_count
        .checked_mul(JOURNAL_INDEX_ENTRY_BYTES as u64)?;
    if header.index_offset < minimum_events_len || file_len < header.index_offset {
        return None;
    }
    let index_len_on_disk = std::fs::metadata(journal_index_path(cache)).ok()?.len();
    if index_len_on_disk < index_len {
        return None;
    }
    Some(JournalImage { header })
}

fn write_journal_header(file: &mut std::fs::File, header: JournalHeader) -> std::io::Result<()> {
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&encode_journal_header(header))
}

fn hash_region(position: u64, bytes: &[u8]) -> u64 {
    xxhash_rust::xxh3::xxh3_64_with_seed(bytes, position.rotate_left(32) ^ bytes.len() as u64)
}

fn journal_chain_seed() -> u64 {
    xxhash_rust::xxh3::xxh3_64(b"hyperlattice-history-event-chain-v1")
}

fn source_hashes(path: &Path, offset: u64) -> Option<(u64, u64)> {
    if offset == 0 {
        return Some((hash_region(0, &[]), hash_region(0, &[])));
    }
    let mut file = std::fs::File::open(path).ok()?;
    let head_len = offset.min(JOURNAL_SAMPLE_BYTES) as usize;
    let mut head = [0; JOURNAL_SAMPLE_BYTES as usize];
    file.read_exact(&mut head[..head_len]).ok()?;
    let boundary_len = offset.min(JOURNAL_SAMPLE_BYTES);
    let boundary_start = offset - boundary_len;
    let mut boundary = [0; JOURNAL_SAMPLE_BYTES as usize];
    file.seek(SeekFrom::Start(boundary_start)).ok()?;
    file.read_exact(&mut boundary[..boundary_len as usize])
        .ok()?;
    Some((
        hash_region(0, &head[..head_len]),
        hash_region(boundary_start, &boundary[..boundary_len as usize]),
    ))
}

fn journal_prefix_valid(path: &Path, header: JournalHeader) -> bool {
    let Some(length) = std::fs::metadata(path).ok().map(|metadata| metadata.len()) else {
        return false;
    };
    length >= header.parsed_offset
        && source_hashes(path, header.parsed_offset).is_some_and(|(head, boundary)| {
            head == header.head_hash && boundary == header.boundary_hash
        })
}

#[derive(Clone, Copy)]
pub(super) struct StreamOptions {
    pub(super) start: u64,
    pub(super) tool_content: bool,
    pub(super) preserve_prefix: usize,
    pub(super) event_limit: Option<usize>,
    pub(super) include_unterminated_eof: bool,
}

fn builder_since_streaming(
    source: &Source,
    options: StreamOptions,
    builder: Builder,
    flush: impl FnMut(AgentEvent),
) -> Option<Result<(Builder, u64, bool), String>> {
    match source {
        Source::Codex(path) => Some(codex::build_since_streaming(path, options, builder, flush)),
        Source::Claude(path) => Some(claude::build_since_streaming(path, options, builder, flush)),
        Source::Devin { .. } | Source::Cursor { .. } | Source::Pi(_) => None,
    }
}

struct HashTee<'a, W> {
    inner: &'a mut W,
    hash: xxhash_rust::xxh3::Xxh3,
}

impl<W: std::io::Write> std::io::Write for HashTee<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let written = self.inner.write(bytes)?;
        self.hash.update(&bytes[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn write_journal_event(
    writer: &mut impl std::io::Write,
    position: u64,
    chain_hash: u64,
    event: &AgentEvent,
) -> std::io::Result<(JournalIndexEntry, u64, u64)> {
    let len = bincode::serialized_size(event).map_err(std::io::Error::other)?;
    if len > u32::MAX as u64 {
        return Err(std::io::Error::other("history event is too large to cache"));
    }
    writer.write_all(&(len as u32).to_le_bytes())?;
    let mut tee = HashTee {
        inner: &mut *writer,
        hash: xxhash_rust::xxh3::Xxh3::with_seed(chain_hash),
    };
    bincode::serialize_into(&mut tee, event).map_err(std::io::Error::other)?;
    let chain_hash = tee.hash.digest();
    Ok((
        JournalIndexEntry {
            offset: position,
            hash: chain_hash,
        },
        chain_hash,
        position + 4 + len,
    ))
}

fn write_journal_events(
    writer: &mut impl std::io::Write,
    mut position: u64,
    mut chain_hash: u64,
    events: &[AgentEvent],
) -> std::io::Result<(Vec<JournalIndexEntry>, u64)> {
    let mut entries = Vec::with_capacity(events.len());
    for event in events {
        let (entry, next_hash, next_position) =
            write_journal_event(writer, position, chain_hash, event)?;
        entries.push(entry);
        chain_hash = next_hash;
        position = next_position;
    }
    Ok((entries, position))
}

fn write_journal_index(
    writer: &mut impl std::io::Write,
    entries: &[JournalIndexEntry],
) -> std::io::Result<()> {
    for entry in entries {
        let mut bytes = [0; JOURNAL_INDEX_ENTRY_BYTES];
        bytes[..8].copy_from_slice(&entry.offset.to_le_bytes());
        bytes[8..].copy_from_slice(&entry.hash.to_le_bytes());
        writer.write_all(&bytes)?;
    }
    Ok(())
}

fn read_index_entries(
    cache: &Path,
    start: u64,
    count: u64,
    events_end: u64,
) -> Option<Vec<JournalIndexEntry>> {
    if count == 0 {
        return Some(Vec::new());
    }
    let byte_start = start.checked_mul(JOURNAL_INDEX_ENTRY_BYTES as u64)?;
    let byte_len = count.checked_mul(JOURNAL_INDEX_ENTRY_BYTES as u64)?;
    let mut file = std::fs::File::open(journal_index_path(cache)).ok()?;
    if file.metadata().ok()?.len() < byte_start.checked_add(byte_len)? {
        return None;
    }
    file.seek(SeekFrom::Start(byte_start)).ok()?;
    let mut raw = vec![0; usize::try_from(byte_len).ok()?];
    file.read_exact(&mut raw).ok()?;
    let mut entries = Vec::with_capacity(usize::try_from(count).ok()?);
    let mut previous = JOURNAL_HEADER_BYTES as u64 - 1;
    for entry in raw.as_chunks::<JOURNAL_INDEX_ENTRY_BYTES>().0 {
        let offset = journal_u64(entry, 0);
        if offset <= previous || offset >= events_end {
            return None;
        }
        previous = offset;
        entries.push(JournalIndexEntry {
            offset,
            hash: journal_u64(entry, 8),
        });
    }
    Some(entries)
}

fn read_index_entry(cache: &Path, seq: u64, events_end: u64) -> Option<JournalIndexEntry> {
    if seq == 0 {
        return None;
    }
    read_index_entries(cache, seq - 1, 1, events_end)?.pop()
}

struct LimitedHashReader<'a, R> {
    inner: &'a mut R,
    remaining: usize,
    hash: xxhash_rust::xxh3::Xxh3,
}

impl<R: Read> Read for LimitedHashReader<'_, R> {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        if self.remaining == 0 {
            return Ok(0);
        }
        let limit = bytes.len().min(self.remaining);
        let read = self.inner.read(&mut bytes[..limit])?;
        self.hash.update(&bytes[..read]);
        self.remaining -= read;
        Ok(read)
    }
}

fn read_journal_events(
    cache: &Path,
    image: &JournalImage,
    start: usize,
    end: usize,
) -> Option<Vec<AgentEvent>> {
    let count = end.saturating_sub(start);
    let mut events = Vec::with_capacity(count + usize::from(image.header.open_turn));
    if count > 0 {
        let entries =
            read_index_entries(cache, start as u64, count as u64, image.header.index_offset)?;
        let mut chain_hash = if start == 0 {
            journal_chain_seed()
        } else {
            read_index_entry(cache, start as u64, image.header.index_offset)?.hash
        };
        let start_offset = entries.first()?.offset;
        let file = std::fs::File::open(journal_events_path(cache)).ok()?;
        let remaining = file
            .metadata()
            .ok()
            .map(|metadata| metadata.len().saturating_sub(start_offset))
            .unwrap_or(0);
        let capacity = usize::try_from(remaining.clamp(4 * 1024, 64 * 1024)).unwrap_or(64 * 1024);
        let mut reader = BufReader::with_capacity(capacity, file);
        reader.seek(SeekFrom::Start(start_offset)).ok()?;
        let mut position = start_offset;
        for entry in entries {
            if entry.offset != position {
                return None;
            }
            let mut len = [0; 4];
            reader.read_exact(&mut len).ok()?;
            let len = u32::from_le_bytes(len) as usize;
            if len > JOURNAL_MAX_EVENT_BYTES
                || entry.offset + 4 + len as u64 > image.header.index_offset
            {
                return None;
            }
            let mut limited = LimitedHashReader {
                inner: &mut reader,
                remaining: len,
                hash: xxhash_rust::xxh3::Xxh3::with_seed(chain_hash),
            };
            let event: AgentEvent = bincode::deserialize_from(&mut limited).ok()?;
            if limited.remaining != 0 || limited.hash.digest() != entry.hash {
                return None;
            }
            chain_hash = entry.hash;
            position = entry.offset + 4 + len as u64;
            events.push(event);
        }
    }
    if count > 0
        && end as u64 == image.header.event_count
        && image.header.open_turn
        && image.header.scan_complete
    {
        events.push(AgentEvent::TurnEnded(StopReason::EndTurn));
    }
    Some(events)
}

fn invalidate_journal(cache: &Path) {
    let _ = std::fs::remove_file(journal_events_path(cache));
    let _ = std::fs::remove_file(journal_index_path(cache));
}

fn rebuild_journal(
    source: &Source,
    cache: &Path,
    tool_content: bool,
) -> Result<Option<JournalImage>, String> {
    let path = match source {
        Source::Codex(path) | Source::Claude(path) => path,
        Source::Devin { .. } | Source::Cursor { .. } | Source::Pi(_) => return Ok(None),
    };
    if std::fs::create_dir_all(cache).is_err() {
        return Ok(None);
    }
    let events_path = journal_events_path(cache);
    let index_path = journal_index_path(cache);
    let Ok(mut events_temporary) = tempfile::NamedTempFile::new_in(cache) else {
        return Ok(None);
    };
    let mut entries = Vec::new();
    let mut position = JOURNAL_HEADER_BYTES as u64;
    let mut chain_hash = journal_chain_seed();
    let mut open_turn = false;
    let mut parsed_offset = 0;
    let mut scan_complete = false;
    let mut write_error = None;
    let mut parse_error = None;
    let mut unsupported = false;
    {
        let mut writer = BufWriter::with_capacity(JOURNAL_IO_BUFFER_BYTES, &mut events_temporary);
        if let Err(error) = writer.write_all(&[0; JOURNAL_HEADER_BYTES]) {
            write_error = Some(error);
        } else {
            let result = {
                let mut flush = |event: AgentEvent| {
                    if write_error.is_some() {
                        return;
                    }
                    match write_journal_event(&mut writer, position, chain_hash, &event) {
                        Ok((entry, next_hash, next_position)) => {
                            entries.push(entry);
                            chain_hash = next_hash;
                            position = next_position;
                        }
                        Err(error) => write_error = Some(error),
                    }
                };
                builder_since_streaming(
                    source,
                    StreamOptions {
                        start: 0,
                        tool_content,
                        preserve_prefix: 0,
                        event_limit: None,
                        include_unterminated_eof: false,
                    },
                    Builder::default(),
                    &mut flush,
                )
            };
            match result {
                Some(Ok((builder, end, completed))) => {
                    open_turn = builder.open_turn;
                    parsed_offset = end;
                    scan_complete = completed;
                    if write_error.is_none() {
                        match write_journal_events(
                            &mut writer,
                            position,
                            chain_hash,
                            &builder.events,
                        ) {
                            Ok((rest, next_position)) => {
                                position = next_position;
                                entries.extend(rest);
                            }
                            Err(error) => write_error = Some(error),
                        }
                    }
                }
                Some(Err(error)) => parse_error = Some(error),
                None => unsupported = true,
            }
        }
        if write_error.is_none()
            && let Err(error) = std::io::Write::flush(&mut writer)
        {
            write_error = Some(error);
        }
    }
    if unsupported {
        return Ok(None);
    }
    if let Some(error) = parse_error {
        return Err(error);
    }
    if write_error.is_some() {
        return Ok(None);
    }
    if events_temporary
        .persist(&events_path)
        .map_err(|error| std::io::Error::other(error.to_string()))
        .and_then(|_| {
            let mut index_temporary = tempfile::NamedTempFile::new_in(cache)?;
            {
                let mut writer =
                    BufWriter::with_capacity(JOURNAL_IO_BUFFER_BYTES, &mut index_temporary);
                write_journal_index(&mut writer, &entries)?;
                std::io::Write::flush(&mut writer)?;
            }
            index_temporary
                .persist(&index_path)
                .map_err(|error| std::io::Error::other(error.to_string()))?;
            Ok(())
        })
        .is_err()
    {
        return Ok(None);
    }

    let Some((head_hash, boundary_hash)) = source_hashes(path, parsed_offset) else {
        return Ok(None);
    };
    let Ok(mut events_file) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(events_path)
    else {
        return Ok(None);
    };
    if write_journal_header(
        &mut events_file,
        JournalHeader {
            parsed_offset,
            event_count: entries.len() as u64,
            index_offset: position,
            head_hash,
            boundary_hash,
            open_turn,
            scan_complete,
        },
    )
    .and_then(|()| events_file.flush())
    .is_ok()
    {
        return Ok(read_journal_image(cache));
    }
    Ok(None)
}

fn update_journal_incrementally(
    source: &Source,
    cache: &Path,
    image: JournalImage,
    tool_content: bool,
    target_event_count: Option<u64>,
) -> Result<Option<(JournalImage, u64, Vec<AgentEvent>)>, String> {
    let count = image.header.event_count;
    if target_event_count.is_some_and(|target| target < count) {
        return Ok(Some((image, count, Vec::new())));
    }
    let event_limit = target_event_count
        .map(|target| usize::try_from(target.saturating_sub(count)).unwrap_or(usize::MAX));
    let tail_entry = if count > 0 {
        read_index_entry(cache, count, image.header.index_offset)
    } else {
        None
    };
    let seed = if count > 0 && image.header.open_turn {
        read_journal_events(cache, &image, count as usize - 1, count as usize)
            .and_then(|events| events.into_iter().next())
    } else {
        None
    };
    if count > 0 && image.header.open_turn && seed.is_none() {
        return Ok(None);
    }
    let seed_len = usize::from(seed.is_some());
    let builder = Builder {
        events: seed.into_iter().collect(),
        open_turn: image.header.open_turn,
    };
    let path = match source {
        Source::Codex(path) | Source::Claude(path) => path,
        Source::Devin { .. } | Source::Cursor { .. } | Source::Pi(_) => return Ok(None),
    };
    let events_path = journal_events_path(cache);
    let index_path = journal_index_path(cache);
    let Ok(mut events_file) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(events_path)
    else {
        return Ok(None);
    };
    let Ok(mut index_file) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(index_path)
    else {
        return Ok(None);
    };
    if events_file.set_len(image.header.index_offset).is_err()
        || index_file
            .set_len(count * JOURNAL_INDEX_ENTRY_BYTES as u64)
            .is_err()
        || events_file
            .seek(SeekFrom::Start(image.header.index_offset))
            .is_err()
        || index_file
            .seek(SeekFrom::Start(count * JOURNAL_INDEX_ENTRY_BYTES as u64))
            .is_err()
    {
        return Ok(None);
    }

    let mut entries = Vec::new();
    let mut appended = Vec::new();
    let mut position = image.header.index_offset;
    let mut chain_hash = tail_entry.map_or_else(journal_chain_seed, |entry| entry.hash);
    let mut write_error = None;
    let result = {
        let mut writer = BufWriter::with_capacity(JOURNAL_IO_BUFFER_BYTES, &mut events_file);
        let result = {
            let mut flush = |event: AgentEvent| {
                if write_error.is_some() {
                    return;
                }
                match write_journal_event(&mut writer, position, chain_hash, &event) {
                    Ok((entry, next_hash, next_position)) => {
                        entries.push(entry);
                        chain_hash = next_hash;
                        position = next_position;
                        remember_appended_event(&mut appended, event);
                    }
                    Err(error) => write_error = Some(error),
                }
            };
            builder_since_streaming(
                source,
                StreamOptions {
                    start: image.header.parsed_offset,
                    tool_content,
                    preserve_prefix: seed_len,
                    event_limit,
                    include_unterminated_eof: false,
                },
                builder,
                &mut flush,
            )
        };
        let result = result.map(|result| {
            result.map(|(mut builder, end, completed)| {
                let tail = builder.events.split_off(seed_len);
                if write_error.is_none() {
                    match write_journal_events(&mut writer, position, chain_hash, &tail) {
                        Ok((rest, next_position)) => {
                            entries.extend(rest);
                            position = next_position;
                            for event in tail {
                                remember_appended_event(&mut appended, event);
                            }
                        }
                        Err(error) => write_error = Some(error),
                    }
                }
                (builder, end, completed)
            })
        });
        if write_error.is_none()
            && let Err(error) = std::io::Write::flush(&mut writer)
        {
            write_error = Some(error);
        }
        result
    };
    let Some(result) = result else {
        return Ok(None);
    };
    let (builder, end, scan_complete) = result?;
    if write_error.is_some() {
        return Ok(None);
    }
    if end == image.header.parsed_offset {
        return Ok(Some((image, count, Vec::new())));
    }
    if write_journal_index(&mut index_file, &entries)
        .and_then(|()| index_file.flush())
        .is_err()
    {
        return Ok(None);
    }
    let Some((head_hash, boundary_hash)) = source_hashes(path, end) else {
        return Ok(None);
    };
    if write_journal_header(
        &mut events_file,
        JournalHeader {
            parsed_offset: end,
            event_count: count + entries.len() as u64,
            index_offset: position,
            head_hash,
            boundary_hash,
            open_turn: builder.open_turn,
            scan_complete,
        },
    )
    .and_then(|()| events_file.flush())
    .is_ok()
    {
        let total = count + entries.len() as u64;
        let appended_base = total.saturating_sub(appended.len() as u64);
        return Ok(read_journal_image(cache).map(|image| (image, appended_base, appended)));
    }
    Ok(None)
}

fn journal_cache_path(source: &Source, cache_dir: &Path, tool_content: bool) -> Option<PathBuf> {
    let (kind, path) = match source {
        Source::Codex(path) => ("codex", path),
        Source::Claude(path) => ("claude", path),
        Source::Devin { .. } | Source::Cursor { .. } | Source::Pi(_) => return None,
    };
    Some(cache_dir.join(event_cache_key(kind, path, tool_content)))
}

fn lock_journal(cache: &Path) -> Option<(std::fs::File, std::sync::MutexGuard<'static, ()>)> {
    static LOCKS: Mutex<BTreeMap<PathBuf, &'static Mutex<()>>> = Mutex::new(BTreeMap::new());
    let local = *LOCKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(cache.to_owned())
        .or_insert_with(|| Box::leak(Box::new(Mutex::new(()))));
    let guard = local
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    std::fs::create_dir_all(cache).ok()?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(cache.join("lock"))
        .ok()?;
    #[cfg(unix)]
    rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive).ok()?;
    Some((file, guard))
}

fn ensure_journal(
    source: &Source,
    cache_dir: &Path,
    tool_content: bool,
    target_event_count: Option<u64>,
) -> Result<Option<JournalState>, String> {
    let (kind, path) = match source {
        Source::Codex(path) => ("codex", path),
        Source::Claude(path) => ("claude", path),
        Source::Devin { .. } | Source::Cursor { .. } | Source::Pi(_) => return Ok(None),
    };
    let length = std::fs::metadata(path)
        .map_err(|error| format!("{}: {error}", path.display()))?
        .len();
    let cache = cache_dir.join(event_cache_key(kind, path, tool_content));
    if let Some(image) = read_journal_image(&cache)
        && journal_prefix_valid(path, image.header)
    {
        if length == image.header.parsed_offset
            || target_event_count.is_some_and(|target| target < image.header.event_count)
        {
            return Ok(Some(JournalState {
                cache,
                image,
                appended_base: image.header.event_count,
                appended: Vec::new(),
            }));
        }
        let refresh_target = target_event_count.map(|target| {
            if target == image.header.event_count {
                target.saturating_add(1)
            } else {
                target
            }
        });
        if length > image.header.parsed_offset
            && let Some((updated, appended_base, appended)) =
                update_journal_incrementally(source, &cache, image, tool_content, refresh_target)?
        {
            return Ok(Some(JournalState {
                cache,
                image: updated,
                appended_base,
                appended,
            }));
        }
    }
    Ok(
        rebuild_journal(source, &cache, tool_content)?.map(|image| JournalState {
            cache,
            image,
            appended_base: image.header.event_count,
            appended: Vec::new(),
        }),
    )
}

fn direct_history_page(source: &Source, tool_content: bool) -> Result<HistoryPage, String> {
    let events = load_complete(source, tool_content)?;
    Ok(HistoryPage {
        base_seq: 0,
        next_seq: events.len() as u64,
        cursor_hash: 0,
        reset: true,
        speculative_tail: false,
        has_more: false,
        events,
    })
}

fn journal_cursor(cache: &Path, image: &JournalImage, seq: u64) -> HistoryCursor {
    let hash = if seq == 0 {
        journal_chain_seed()
    } else {
        read_index_entry(cache, seq, image.header.index_offset).map_or(0, |entry| entry.hash)
    };
    HistoryCursor { seq, hash }
}

pub fn load_cached_page(
    source: &Source,
    cache_dir: &Path,
    tool_content: bool,
    after: Option<HistoryCursor>,
) -> Result<HistoryPage, String> {
    load_cached_page_impl(source, cache_dir, tool_content, after, 0)
}

pub fn load_cached_forward_page(
    source: &Source,
    cache_dir: &Path,
    tool_content: bool,
    after: HistoryCursor,
    limit: u32,
) -> Result<HistoryPage, String> {
    load_cached_page_impl(
        source,
        cache_dir,
        tool_content,
        Some(after),
        u64::from(limit),
    )
}

fn load_cached_page_impl(
    source: &Source,
    cache_dir: &Path,
    tool_content: bool,
    after: Option<HistoryCursor>,
    limit: u64,
) -> Result<HistoryPage, String> {
    let Some(cache_path) = journal_cache_path(source, cache_dir, tool_content) else {
        return direct_history_page(source, tool_content);
    };
    let Some(_lock) = lock_journal(&cache_path) else {
        return direct_history_page(source, tool_content);
    };
    let target_event_count = if limit > 0 {
        after.map(|cursor| cursor.seq.saturating_add(limit))
    } else {
        None
    };
    let Some(state) = ensure_journal(source, cache_dir, tool_content, target_event_count)? else {
        return direct_history_page(source, tool_content);
    };
    let cache = state.cache;
    let mut image = state.image;
    let mut appended_base = state.appended_base;
    let mut appended = state.appended;
    let mut total = image.header.event_count;
    let mut valid_after = after.is_some_and(|cursor| {
        cursor.seq <= total && journal_cursor(&cache, &image, cursor.seq).hash == cursor.hash
    });
    if after.is_some() && !valid_after && target_event_count.is_some() {
        let source_incomplete = match source {
            Source::Codex(path) | Source::Claude(path) => std::fs::metadata(path)
                .map(|metadata| metadata.len() > image.header.parsed_offset)
                .unwrap_or(false),
            Source::Devin { .. } | Source::Cursor { .. } | Source::Pi(_) => false,
        };
        if source_incomplete
            && let Some(complete_state) = ensure_journal(source, cache_dir, tool_content, None)?
        {
            image = complete_state.image;
            appended_base = complete_state.appended_base;
            appended = complete_state.appended;
            total = image.header.event_count;
            valid_after = after.is_some_and(|cursor| {
                cursor.seq <= total
                    && journal_cursor(&cache, &image, cursor.seq).hash == cursor.hash
            });
        }
    }
    let base_seq = match after {
        Some(cursor) if valid_after => cursor.seq,
        _ => 0,
    };
    let reset = after.is_none() || !valid_after;
    let end_seq = if valid_after && limit > 0 {
        base_seq.saturating_add(limit).min(total)
    } else {
        total
    };
    let start_seq = if reset && limit > 0 {
        end_seq.saturating_sub(limit)
    } else {
        base_seq
    };
    let replayed = (!appended.is_empty())
        .then(|| replay_appended_events(appended, appended_base, start_seq, end_seq))
        .flatten();
    let replaying_appended = replayed.is_some();
    let mut events = if let Some(events) = replayed {
        events
    } else {
        let (start, end) = (start_seq as usize, end_seq as usize);
        let Some(events) = read_journal_events(&cache, &image, start, end) else {
            invalidate_journal(&cache);
            return direct_history_page(source, tool_content);
        };
        events
    };
    if replaying_appended
        && end_seq == total
        && image.header.open_turn
        && image.header.scan_complete
        && !events.is_empty()
    {
        events.push(AgentEvent::TurnEnded(StopReason::EndTurn));
    }
    let cursor = journal_cursor(&cache, &image, end_seq);
    let speculative_tail = end_seq == total
        && image.header.open_turn
        && image.header.scan_complete
        && !events.is_empty();
    let has_more =
        valid_after && (end_seq < total || (!events.is_empty() && !image.header.scan_complete));
    Ok(HistoryPage {
        base_seq: start_seq,
        events,
        next_seq: cursor.seq,
        cursor_hash: cursor.hash,
        reset,
        speculative_tail,
        has_more,
    })
}

pub fn load_cached_range_page(
    source: &Source,
    cache_dir: &Path,
    tool_content: bool,
    after: HistoryCursor,
    before_seq: u64,
    limit: usize,
) -> Result<HistoryPage, String> {
    let Some(cache_path) = journal_cache_path(source, cache_dir, tool_content) else {
        return direct_history_page(source, tool_content);
    };
    let Some(_lock) = lock_journal(&cache_path) else {
        return direct_history_page(source, tool_content);
    };
    let Some(state) = ensure_journal(source, cache_dir, tool_content, Some(after.seq))? else {
        return direct_history_page(source, tool_content);
    };
    let cache = state.cache;
    let image = state.image;
    let total = image.header.event_count;
    let valid_after =
        after.seq <= total && journal_cursor(&cache, &image, after.seq).hash == after.hash;
    if !valid_after {
        drop(_lock);
        return load_cached_page(source, cache_dir, tool_content, Some(after));
    }
    let end = before_seq.min(after.seq);
    let limit = if limit == 0 {
        MAX_EVENTS as u64
    } else {
        limit as u64
    };
    let start = end.saturating_sub(limit);
    let Some(events) = read_journal_events(&cache, &image, start as usize, end as usize) else {
        invalidate_journal(&cache);
        return direct_history_page(source, tool_content);
    };
    let speculative_tail =
        end == total && image.header.open_turn && image.header.scan_complete && !events.is_empty();
    Ok(HistoryPage {
        base_seq: start,
        events,
        next_seq: after.seq,
        cursor_hash: after.hash,
        reset: false,
        speculative_tail,
        has_more: false,
    })
}

pub fn bounded_history_page(mut page: HistoryPage) -> HistoryPage {
    if page.events.len() > MAX_EVENTS {
        let from = page.events.len() - MAX_EVENTS;
        let start = page.events[from..]
            .iter()
            .position(|event| matches!(event, AgentEvent::UserMessage(_)))
            .map_or(from, |offset| from + offset);
        page.events.drain(..start);
        page.base_seq += start as u64;
    }
    page
}

fn bounded_history_events(events: Vec<AgentEvent>) -> Vec<AgentEvent> {
    bounded_history_page(HistoryPage {
        base_seq: 0,
        events,
        next_seq: 0,
        cursor_hash: 0,
        reset: true,
        speculative_tail: false,
        has_more: false,
    })
    .events
}

fn hex_bytes(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn event_cache_key(kind: &str, path: &Path, tool_content: bool) -> String {
    let mut hash = Sha256::new();
    hash.update(b"hyperlattice-history-journal-v4\0");
    hash.update(kind.as_bytes());
    hash.update([0]);
    hash.update([u8::from(tool_content)]);
    hash.update(path.as_os_str().as_encoded_bytes());
    hex_bytes(&hash.finalize())
}

fn cached_journal_lag(source: &Source, cache_dir: &Path, tool_content: bool) -> Option<u64> {
    let (kind, path) = match source {
        Source::Codex(path) => ("codex", path),
        Source::Claude(path) => ("claude", path),
        Source::Devin { .. } | Source::Cursor { .. } | Source::Pi(_) => return None,
    };
    let length = std::fs::metadata(path).ok()?.len();
    let cache = cache_dir.join(event_cache_key(kind, path, tool_content));
    read_journal_image(&cache).and_then(|image| {
        (length >= image.header.parsed_offset && journal_prefix_valid(path, image.header))
            .then_some(length - image.header.parsed_offset)
    })
}

pub fn cached_events_fresh(source: &Source, cache_dir: &Path, tool_content: bool) -> bool {
    cached_journal_lag(source, cache_dir, tool_content) == Some(0)
}

pub fn cached_events_lag(source: &Source, cache_dir: &Path, tool_content: bool) -> Option<u64> {
    cached_journal_lag(source, cache_dir, tool_content)
}

fn journal_tail_page(cache: &Path, image: &JournalImage) -> Option<HistoryPage> {
    let total = image.header.event_count;
    let start = total.saturating_sub(MAX_EVENTS as u64);
    let events = read_journal_events(cache, image, start as usize, total as usize)?;
    let cursor = journal_cursor(cache, image, total);
    let speculative_tail =
        image.header.open_turn && image.header.scan_complete && !events.is_empty();
    Some(bounded_history_page(HistoryPage {
        base_seq: start,
        events,
        next_seq: cursor.seq,
        cursor_hash: cursor.hash,
        reset: true,
        speculative_tail,
        has_more: false,
    }))
}

pub fn ensure_history_tail_page(
    source: &Source,
    cache_dir: &Path,
    tool_content: bool,
) -> Result<Option<HistoryPage>, String> {
    let Some(cache_path) = journal_cache_path(source, cache_dir, tool_content) else {
        return Ok(None);
    };
    let Some(_lock) = lock_journal(&cache_path) else {
        return Ok(None);
    };
    Ok(
        ensure_journal(source, cache_dir, tool_content, None)?.and_then(|state| {
            let total = state.image.header.event_count;
            let start = total.saturating_sub(MAX_EVENTS as u64);
            let page = replay_appended_events(state.appended, state.appended_base, start, total)
                .map(|mut events| {
                    let speculative_tail = state.image.header.open_turn
                        && state.image.header.scan_complete
                        && !events.is_empty();
                    if speculative_tail {
                        events.push(AgentEvent::TurnEnded(StopReason::EndTurn));
                    }
                    let cursor = journal_cursor(&state.cache, &state.image, total);
                    bounded_history_page(HistoryPage {
                        base_seq: start,
                        events,
                        next_seq: cursor.seq,
                        cursor_hash: cursor.hash,
                        reset: true,
                        speculative_tail,
                        has_more: false,
                    })
                })
                .or_else(|| journal_tail_page(&state.cache, &state.image));
            if page.is_none() {
                invalidate_journal(&state.cache);
            }
            page
        }),
    )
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
    if matches!(
        source,
        Source::Devin { .. } | Source::Cursor { .. } | Source::Pi(_)
    ) {
        return if complete {
            load_complete(source, tool_content)
        } else if tool_content {
            load(source)
        } else {
            load_without_tool_outputs(source)
        };
    }
    let page = load_cached_page(source, cache_dir, tool_content, None)?;
    if complete {
        Ok(page.events)
    } else {
        Ok(bounded_history_events(page.events))
    }
}

const SEARCH_CACHE_MAGIC: &[u8; 8] = b"HLSRCH07";
const SEARCH_FILTER_BYTES: usize = 8192;
const SEARCH_CACHE_HEADER: usize = 8 + 8 + 8 + 4 + 4 + 8 + 8 + 8 + 8 + 8 + 8 + SEARCH_FILTER_BYTES;
const SEARCH_CACHE_STABLE: u32 = 1;
const SEARCH_CACHE_OPEN_TURN: u32 = 2;
const SEARCH_CACHE_QUERY_LIMIT: usize = 8;
const SEARCH_CACHE_MAX_QUERY_BYTES: usize = 4096;

#[derive(Clone)]
struct SearchCacheHeader {
    len: u64,
    modified_secs: i64,
    modified_nanos: u32,
    stable: bool,
    open_turn: bool,
    parsed_offset: u64,
    events: u64,
    head_hash: u64,
    boundary_hash: u64,
    tail_offset: u64,
    filter: [u8; SEARCH_FILTER_BYTES],
}

impl SearchCacheHeader {
    fn matches_fingerprint(&self, fingerprint: FileFingerprint) -> bool {
        self.len == fingerprint.len
            && self.modified_secs == fingerprint.modified_secs
            && self.modified_nanos == fingerprint.modified_nanos
    }
}

fn search_cache_key(kind: &str, path: &Path) -> String {
    let mut hash = Sha256::new();
    hash.update(b"hyperlattice-history-search-v2\0");
    hash.update(kind.as_bytes());
    hash.update([0]);
    hash.update(path.as_os_str().as_encoded_bytes());
    hex_bytes(&hash.finalize())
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

fn encode_search_header(header: &SearchCacheHeader) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(SEARCH_CACHE_HEADER);
    bytes.extend_from_slice(SEARCH_CACHE_MAGIC);
    bytes.extend_from_slice(&header.len.to_le_bytes());
    bytes.extend_from_slice(&header.modified_secs.to_le_bytes());
    bytes.extend_from_slice(&header.modified_nanos.to_le_bytes());
    let flags = if header.stable {
        SEARCH_CACHE_STABLE
    } else {
        0
    } | if header.open_turn {
        SEARCH_CACHE_OPEN_TURN
    } else {
        0
    };
    bytes.extend_from_slice(&flags.to_le_bytes());
    bytes.extend_from_slice(&header.parsed_offset.to_le_bytes());
    bytes.extend_from_slice(&header.events.to_le_bytes());
    bytes.extend_from_slice(&header.head_hash.to_le_bytes());
    bytes.extend_from_slice(&header.boundary_hash.to_le_bytes());
    bytes.extend_from_slice(&header.tail_offset.to_le_bytes());
    let checksum_offset = bytes.len();
    bytes.extend_from_slice(&0u64.to_le_bytes());
    bytes.extend_from_slice(&header.filter);
    let checksum = xxhash_rust::xxh3::xxh3_64(&bytes);
    bytes[checksum_offset..checksum_offset + 8].copy_from_slice(&checksum.to_le_bytes());
    bytes
}

fn decode_search_header(bytes: &[u8; SEARCH_CACHE_HEADER]) -> Option<SearchCacheHeader> {
    if bytes[..8] != *SEARCH_CACHE_MAGIC {
        return None;
    }
    let read_u64 =
        |offset: usize| u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap());
    let flags = u32::from_le_bytes(bytes[28..32].try_into().unwrap());
    let checksum = read_u64(72);
    let mut checksummed = *bytes;
    checksummed[72..80].fill(0);
    if xxhash_rust::xxh3::xxh3_64(&checksummed) != checksum {
        return None;
    }
    Some(SearchCacheHeader {
        len: read_u64(8),
        modified_secs: i64::from_le_bytes(bytes[16..24].try_into().unwrap()),
        modified_nanos: u32::from_le_bytes(bytes[24..28].try_into().unwrap()),
        stable: flags & SEARCH_CACHE_STABLE != 0,
        open_turn: flags & SEARCH_CACHE_OPEN_TURN != 0,
        parsed_offset: read_u64(32),
        events: read_u64(40),
        head_hash: read_u64(48),
        boundary_hash: read_u64(56),
        tail_offset: read_u64(64),
        filter: bytes[80..SEARCH_CACHE_HEADER].try_into().ok()?,
    })
}

fn read_search_header(file: &mut std::fs::File) -> Option<SearchCacheHeader> {
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut bytes = [0; SEARCH_CACHE_HEADER];
    file.read_exact(&mut bytes).ok()?;
    decode_search_header(&bytes)
}

fn count_search_entries<R: BufRead + Seek>(
    reader: &mut R,
    events: u64,
    needle: &[u8],
) -> Option<(usize, u64)> {
    let mut matches = 0;
    let mut bytes = 0u64;
    let mut scratch = SearchScanScratch::default();
    for _ in 0..events {
        let mut len_bytes = [0; 4];
        reader.read_exact(&mut len_bytes).ok()?;
        let text_len = u32::from_le_bytes(len_bytes) as usize;
        if stream_contains_with_scratch(reader, text_len, needle, &mut scratch)? {
            matches += 1;
        }
        bytes = bytes.checked_add(4 + text_len as u64)?;
    }
    Some((matches, bytes))
}

struct SearchCacheTail {
    seed: Option<AgentEvent>,
    queries: Vec<(Vec<u8>, u64)>,
}

fn read_search_tail(file: &mut std::fs::File, entries_end: u64) -> Option<SearchCacheTail> {
    file.seek(SeekFrom::Start(entries_end)).ok()?;
    let mut len = [0; 4];
    file.read_exact(&mut len).ok()?;
    let len = u32::from_le_bytes(len) as usize;
    if len > 1 {
        return None;
    }
    let mut bytes = [0; 1];
    file.read_exact(&mut bytes[..len]).ok()?;
    let seed = match (len, bytes[0]) {
        (0, _) => None,
        (1, 1) => Some(AgentEvent::TextDelta(String::new())),
        (1, 2) => Some(AgentEvent::TurnEnded(StopReason::EndTurn)),
        _ => return None,
    };
    let mut count = [0; 4];
    file.read_exact(&mut count).ok()?;
    let count = u32::from_le_bytes(count) as usize;
    if count > SEARCH_CACHE_QUERY_LIMIT {
        return None;
    }
    let mut queries = Vec::with_capacity(count);
    for _ in 0..count {
        let mut len = [0; 4];
        file.read_exact(&mut len).ok()?;
        let len = u32::from_le_bytes(len) as usize;
        if len > SEARCH_CACHE_MAX_QUERY_BYTES {
            return None;
        }
        let mut query = vec![0; len];
        file.read_exact(&mut query).ok()?;
        let mut matches = [0; 8];
        file.read_exact(&mut matches).ok()?;
        queries.push((query, u64::from_le_bytes(matches)));
    }
    let mut trailing = [0];
    if file.read(&mut trailing).ok()? != 0 {
        return None;
    }
    Some(SearchCacheTail { seed, queries })
}

fn cached_query_count(queries: &[(Vec<u8>, u64)], needle: &[u8]) -> Option<u64> {
    queries
        .iter()
        .find(|(query, _)| query == needle)
        .map(|(_, matches)| *matches)
}

fn remember_query_count(queries: &mut Vec<(Vec<u8>, u64)>, needle: &[u8], matches: usize) {
    if needle.len() > SEARCH_CACHE_MAX_QUERY_BYTES {
        return;
    }
    queries.retain(|(query, _)| query != needle);
    queries.push((needle.to_vec(), matches as u64));
    if queries.len() > SEARCH_CACHE_QUERY_LIMIT {
        queries.remove(0);
    }
}

fn lock_search_cache(cache: &Path) -> Option<(std::fs::File, std::sync::MutexGuard<'static, ()>)> {
    static LOCKS: Mutex<BTreeMap<PathBuf, &'static Mutex<()>>> = Mutex::new(BTreeMap::new());
    let local = *LOCKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(cache.to_owned())
        .or_insert_with(|| Box::leak(Box::new(Mutex::new(()))));
    let guard = local
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    std::fs::create_dir_all(cache.parent()?).ok()?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(cache.with_extension("lock"))
        .ok()?;
    #[cfg(unix)]
    rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive).ok()?;
    #[cfg(not(unix))]
    file.lock().ok()?;
    Some((file, guard))
}

fn count_search_cache_entries(
    file: &mut std::fs::File,
    header: &SearchCacheHeader,
    needle: &[u8],
) -> Option<usize> {
    if file.metadata().ok()?.len() < header.tail_offset {
        return None;
    }
    if search_filter_rules_out(&header.filter, needle) {
        return Some(0);
    }
    let entries_bytes = header.tail_offset.checked_sub(SEARCH_CACHE_HEADER as u64)?;
    file.seek(SeekFrom::Start(SEARCH_CACHE_HEADER as u64))
        .ok()?;
    let mut reader = BufReader::with_capacity(128 * 1024, file);
    let (matches, counted_bytes) = count_search_entries(&mut reader, header.events, needle)?;
    (counted_bytes == entries_bytes).then_some(matches)
}

fn count_search_cache(
    mut file: std::fs::File,
    fingerprint: FileFingerprint,
    needle: &[u8],
) -> Option<usize> {
    let header = read_search_header(&mut file)?;
    if !header.matches_fingerprint(fingerprint) {
        return None;
    }
    if search_filter_rules_out(&header.filter, needle) {
        return Some(0);
    }
    let tail = read_search_tail(&mut file, header.tail_offset)?;
    if let Some(matches) = cached_query_count(&tail.queries, needle) {
        return usize::try_from(matches).ok();
    }
    count_search_cache_entries(&mut file, &header, needle)
}

fn search_event_text(event: &AgentEvent, reusable: &mut String) -> String {
    reusable.clear();
    append_event_search_text(reusable, event);
    lowercase_search_text(std::mem::take(reusable))
}

fn write_search_tail(
    writer: &mut impl std::io::Write,
    seed: Option<&AgentEvent>,
    queries: &[(Vec<u8>, u64)],
) -> std::io::Result<()> {
    if let Some(seed) = seed {
        let marker = if matches!(seed, AgentEvent::TextDelta(_)) {
            1
        } else {
            2
        };
        writer.write_all(&1u32.to_le_bytes())?;
        writer.write_all(&[marker])?;
    } else {
        writer.write_all(&0u32.to_le_bytes())?;
    }
    writer.write_all(&(queries.len() as u32).to_le_bytes())?;
    for (query, matches) in queries {
        writer.write_all(&(query.len() as u32).to_le_bytes())?;
        writer.write_all(query)?;
        writer.write_all(&matches.to_le_bytes())?;
    }
    Ok(())
}

#[derive(Default)]
struct SearchScanScratch {
    tail: Vec<u8>,
    boundary: Vec<u8>,
}

#[cfg(test)]
fn stream_contains<R: Read + Seek>(
    reader: &mut R,
    remaining: usize,
    needle: &[u8],
) -> Option<bool> {
    let mut buffered = BufReader::with_capacity(64 * 1024, reader);
    stream_contains_with_scratch(
        &mut buffered,
        remaining,
        needle,
        &mut SearchScanScratch::default(),
    )
}

fn stream_contains_with_scratch<R: BufRead + Seek>(
    reader: &mut R,
    mut remaining: usize,
    needle: &[u8],
    scratch: &mut SearchScanScratch,
) -> Option<bool> {
    let can_match = needle.len() <= remaining;
    let overlap = needle.len().saturating_sub(1);
    scratch.tail.clear();
    scratch.boundary.clear();
    let mut found = needle.is_empty();
    while remaining > 0 {
        if found {
            // A match anywhere in an entry counts that entry once. The rest of a
            // matched entry cannot change the result, so seek past large outputs
            // instead of copying them through the search buffer.
            reader.seek_relative(remaining as i64).ok()?;
            break;
        }
        let amount = {
            let buffer = reader.fill_buf().ok()?;
            if buffer.is_empty() {
                return None;
            }
            let amount = buffer.len().min(remaining);
            let chunk = &buffer[..amount];
            if !found && can_match {
                if overlap > 0 && !scratch.tail.is_empty() {
                    let boundary_read = overlap.min(amount);
                    scratch.boundary.clear();
                    scratch.boundary.extend_from_slice(&scratch.tail);
                    scratch.boundary.extend_from_slice(&chunk[..boundary_read]);
                    found = memchr::memmem::find(&scratch.boundary, needle).is_some();
                }
                if !found {
                    found = memchr::memmem::find(chunk, needle).is_some();
                }
                if overlap > 0 {
                    if amount >= overlap {
                        scratch.tail.clear();
                        scratch
                            .tail
                            .extend_from_slice(&chunk[amount - overlap..amount]);
                    } else {
                        scratch.tail.extend_from_slice(&chunk[..amount]);
                        if scratch.tail.len() > overlap {
                            scratch.tail.drain(..scratch.tail.len() - overlap);
                        }
                    }
                }
            }
            amount
        };
        reader.consume(amount);
        remaining -= amount;
    }
    Some(found)
}

#[cold]
#[inline(never)]
fn fold_nonascii_search_text(text: &str) -> String {
    fold_search_text(text)
}

fn lowercase_search_text(mut text: String) -> String {
    if text.is_ascii() {
        text.make_ascii_lowercase();
        text
    } else {
        fold_nonascii_search_text(&text)
    }
}

fn source_ends_with_newline(path: &Path, len: u64) -> bool {
    if len == 0 {
        return true;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    if file.seek(SeekFrom::Start(len - 1)).is_err() {
        return false;
    }
    let mut byte = [0];
    file.read_exact(&mut byte).is_ok() && byte[0] == b'\n'
}

struct SearchWriteState<'finder, 'needle, 'state> {
    finder: &'finder memchr::memmem::Finder<'needle>,
    filter: &'state mut [u8; SEARCH_FILTER_BYTES],
    matches: &'state mut usize,
    events_len: &'state mut u64,
    entries_bytes: &'state mut u64,
    text: &'state mut String,
    write_error: &'state mut bool,
}

fn compact_search_seed(event: &AgentEvent) -> AgentEvent {
    // Incremental parsing uses the seed only for turn adjacency; the full event is not replayed.
    if matches!(event, AgentEvent::TextDelta(_)) {
        AgentEvent::TextDelta(String::new())
    } else {
        AgentEvent::TurnEnded(StopReason::EndTurn)
    }
}

fn write_search_event(
    writer: &mut impl std::io::Write,
    event: &AgentEvent,
    state: &mut SearchWriteState<'_, '_, '_>,
) {
    *state.events_len += 1;
    let mut lowered = search_event_text(event, state.text);
    *state.entries_bytes += 4 + lowered.len() as u64;
    search_filter_add(state.filter, lowered.as_bytes());
    if state.finder.find(lowered.as_bytes()).is_some() {
        *state.matches += 1;
    }
    if !*state.write_error {
        *state.write_error = writer
            .write_all(&(lowered.len() as u32).to_le_bytes())
            .and_then(|()| writer.write_all(lowered.as_bytes()))
            .is_err();
    }
    lowered.clear();
    *state.text = lowered;
}

fn count_and_write_search_cache_streaming(
    source: &Source,
    source_path: &Path,
    cache: &Path,
    dir: &Path,
    fingerprint: FileFingerprint,
    needle: &[u8],
) -> Option<Result<usize, String>> {
    let cache_dir_ready = std::fs::create_dir_all(dir).is_ok();
    let finder = memchr::memmem::Finder::new(needle);
    let mut matches = 0;
    let mut events_len = 0u64;
    let mut entries_bytes = 0u64;
    let mut filter = [0; SEARCH_FILTER_BYTES];
    let mut text = String::new();
    let mut temporary = cache_dir_ready
        .then(|| tempfile::NamedTempFile::new_in(dir).ok())
        .flatten();
    let mut write_error = false;
    let mut writer = temporary.as_mut().map(|file| {
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        write_error = writer.write_all(&[0; SEARCH_CACHE_HEADER]).is_err();
        writer
    });
    let mut write = SearchWriteState {
        finder: &finder,
        filter: &mut filter,
        matches: &mut matches,
        events_len: &mut events_len,
        entries_bytes: &mut entries_bytes,
        text: &mut text,
        write_error: &mut write_error,
    };
    let result = {
        let mut flush = |event: AgentEvent| {
            if let Some(writer) = writer.as_mut() {
                write_search_event(writer, &event, &mut write);
            } else {
                write_search_event(&mut std::io::sink(), &event, &mut write);
            }
        };
        builder_since_streaming(
            source,
            StreamOptions {
                start: 0,
                tool_content: true,
                preserve_prefix: 0,
                event_limit: None,
                include_unterminated_eof: true,
            },
            Builder::default(),
            &mut flush,
        )?
    };
    let (mut builder, end, _) = match result {
        Ok(done) => done,
        Err(error) => return Some(Err(error)),
    };
    let open_turn = builder.open_turn;
    let terminal = builder.events.last().map(compact_search_seed);
    for event in builder.events.drain(..) {
        if let Some(writer) = writer.as_mut() {
            write_search_event(writer, &event, &mut write);
        } else {
            write_search_event(&mut std::io::sink(), &event, &mut write);
        }
    }
    if let Some(writer) = writer.as_mut()
        && !write_error
    {
        let seed = terminal.as_ref();
        let mut queries = Vec::new();
        remember_query_count(&mut queries, needle, matches);
        write_error = write_search_tail(writer, seed, &queries)
            .and_then(|()| writer.flush())
            .is_err();
    }
    drop(writer);
    if let Some(mut file) = temporary.take()
        && !write_error
    {
        let stable = source_ends_with_newline(source_path, fingerprint.len);
        let Some((head_hash, boundary_hash)) = source_hashes(source_path, end) else {
            return Some(Ok(matches));
        };
        let header = SearchCacheHeader {
            len: fingerprint.len,
            modified_secs: fingerprint.modified_secs,
            modified_nanos: fingerprint.modified_nanos,
            stable,
            open_turn,
            parsed_offset: end,
            events: events_len,
            head_hash,
            boundary_hash,
            tail_offset: SEARCH_CACHE_HEADER as u64 + entries_bytes,
            filter,
        };
        write_error = file
            .seek(SeekFrom::Start(0))
            .and_then(|_| file.write_all(&encode_search_header(&header)))
            .and_then(|()| file.flush())
            .is_err();
        if !write_error {
            let _ = file.persist(cache);
        }
    }
    Some(Ok(matches))
}

fn count_and_update_search_cache(
    source: &Source,
    path: &Path,
    cache: &Path,
    fingerprint: FileFingerprint,
    needle: &[u8],
) -> Option<Result<usize, String>> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(cache)
        .ok()?;
    let header = read_search_header(&mut file)?;
    if header.parsed_offset != header.len || fingerprint.len <= header.parsed_offset {
        return None;
    }
    let parse_start = if header.stable {
        header.parsed_offset
    } else {
        // An unterminated final record is already represented in the cache. It can be
        // reused only when the append completes that exact record with a newline; any
        // other byte changes the record and requires a rebuild.
        let mut source = std::fs::File::open(path).ok()?;
        source.seek(SeekFrom::Start(header.parsed_offset)).ok()?;
        let mut byte = [0];
        source.read_exact(&mut byte).ok()?;
        if byte[0] != b'\n' {
            return None;
        }
        header.parsed_offset + 1
    };
    let prefix_valid = source_hashes(path, header.parsed_offset).is_some_and(|(head, boundary)| {
        head == header.head_hash && boundary == header.boundary_hash
    });
    if !prefix_valid {
        return None;
    }
    let existing_entries_bytes = header.tail_offset.checked_sub(SEARCH_CACHE_HEADER as u64)?;
    let entries_end = header.tail_offset;
    let tail = read_search_tail(&mut file, entries_end)?;
    let seed = tail.seed;
    let mut queries = tail.queries;
    let mut matches = if let Some(matches) = cached_query_count(&queries, needle) {
        usize::try_from(matches).ok()?
    } else {
        file.seek(SeekFrom::Start(SEARCH_CACHE_HEADER as u64))
            .ok()?;
        let mut reader = BufReader::with_capacity(128 * 1024, &mut file);
        let (matches, counted_bytes) = count_search_entries(&mut reader, header.events, needle)?;
        if counted_bytes != existing_entries_bytes {
            return None;
        }
        matches
    };
    let seed_len = usize::from(seed.is_some());
    file.set_len(entries_end).ok()?;
    file.seek(SeekFrom::Start(entries_end)).ok()?;

    let finder = memchr::memmem::Finder::new(needle);
    let mut filter = header.filter;
    let mut events_len = 0u64;
    let mut entries_bytes = existing_entries_bytes;
    let mut write_error = false;
    let mut text = String::new();
    let mut writer = BufWriter::with_capacity(64 * 1024, &mut file);
    let mut terminal = seed.clone();
    let builder = Builder {
        events: seed.iter().cloned().collect(),
        open_turn: header.open_turn,
    };
    let mut write = SearchWriteState {
        finder: &finder,
        filter: &mut filter,
        matches: &mut matches,
        events_len: &mut events_len,
        entries_bytes: &mut entries_bytes,
        text: &mut text,
        write_error: &mut write_error,
    };
    let result = {
        let mut flush = |event: AgentEvent| {
            write_search_event(&mut writer, &event, &mut write);
        };
        builder_since_streaming(
            source,
            StreamOptions {
                start: parse_start,
                tool_content: true,
                preserve_prefix: seed_len,
                event_limit: None,
                include_unterminated_eof: false,
            },
            builder,
            &mut flush,
        )?
    };
    let (mut builder, end, completed) = match result {
        Ok(done) => done,
        Err(error) => return Some(Err(error)),
    };
    if !completed || end != fingerprint.len {
        return None;
    }
    let open_turn = builder.open_turn;
    let tail = builder.events.split_off(seed_len);
    if let Some(last) = tail.last() {
        terminal = Some(compact_search_seed(last));
    }
    for event in tail {
        write_search_event(&mut writer, &event, &mut write);
    }
    if !write_error {
        // Counts for other queries refer to the old prefix. Keep only the query whose
        // appended events were counted above rather than publishing stale results.
        queries.retain(|(query, _)| query == needle);
        remember_query_count(&mut queries, needle, matches);
        write_error = write_search_tail(&mut writer, terminal.as_ref(), &queries)
            .and_then(|()| writer.flush())
            .is_err();
    } else {
        let _ = writer.flush();
    }
    drop(writer);
    if write_error {
        return Some(Ok(matches));
    }
    let Some((head_hash, boundary_hash)) = source_hashes(path, end) else {
        return Some(Ok(matches));
    };
    let updated = SearchCacheHeader {
        len: fingerprint.len,
        modified_secs: fingerprint.modified_secs,
        modified_nanos: fingerprint.modified_nanos,
        stable: true,
        open_turn,
        parsed_offset: end,
        events: header.events + events_len,
        head_hash,
        boundary_hash,
        tail_offset: SEARCH_CACHE_HEADER as u64 + entries_bytes,
        filter,
    };
    if file
        .seek(SeekFrom::Start(0))
        .and_then(|_| file.write_all(&encode_search_header(&updated)))
        .and_then(|()| file.flush())
        .is_err()
    {
        return Some(Ok(matches));
    }
    Some(Ok(matches))
}

pub fn count_matches_cached(
    source: &Source,
    cache_root: &Path,
    query: &str,
    truncate_turn: Option<usize>,
) -> Result<usize, String> {
    let needle = fold_search_text(query).into_bytes();
    let direct_count = |events: Vec<AgentEvent>| {
        truncate_turn
            .map(|turn| truncate(&events, turn))
            .unwrap_or(events)
            .iter()
            .filter(|event| event_matches_search(event, query))
            .count()
    };
    if truncate_turn.is_some() {
        return Ok(direct_count(load_cached_complete(
            source,
            &cache_root.join("history-events"),
            true,
        )?));
    }
    if needle.is_empty() {
        return Ok(direct_count(load_complete(source, true)?));
    }
    let (kind, path) = match source {
        Source::Codex(path) => ("codex", path),
        Source::Claude(path) => ("claude", path),
        Source::Devin { .. } | Source::Cursor { .. } | Source::Pi(_) => {
            return Ok(direct_count(load_complete(source, true)?));
        }
    };
    let Some(fingerprint) = FileFingerprint::at(path) else {
        return Ok(direct_count(load_complete(source, true)?));
    };
    let search_dir = cache_root.join("history-search-events");
    let cache = search_dir.join(search_cache_key(kind, path));
    let mut cache_file = std::fs::File::open(&cache).ok();
    let cache_exists = cache_file.is_some();
    let exact_cache_header = cache_file
        .as_mut()
        .and_then(read_search_header)
        .filter(|header| header.matches_fingerprint(fingerprint));
    let exact_cache_present = exact_cache_header.is_some();
    if let Some(header) = exact_cache_header {
        // Incremental updates leave existing entries in place and publish their header last.
        if let Some(mut file) = cache_file
            && let Some(matches) = count_search_cache_entries(&mut file, &header, &needle)
        {
            return Ok(matches);
        }
        if let Some(_lock) = lock_search_cache(&cache)
            && let Ok(file) = std::fs::File::open(&cache)
            && let Some(matches) = count_search_cache(file, fingerprint, &needle)
        {
            return Ok(matches);
        }
    }
    if ascii_file_may_contain(path, &fold_search_text(query)) == Some(false)
        && !cached_events_fresh(source, &cache_root.join("history-events"), true)
    {
        return Ok(0);
    }
    if !exact_cache_present
        && cache_exists
        && let Some(_lock) = lock_search_cache(&cache)
    {
        if let Ok(file) = std::fs::File::open(&cache)
            && let Some(matches) = count_search_cache(file, fingerprint, &needle)
        {
            return Ok(matches);
        }
        if let Some(result) =
            count_and_update_search_cache(source, path, &cache, fingerprint, &needle)
        {
            return result;
        }
    }
    if let Some(result) = count_and_write_search_cache_streaming(
        source,
        path,
        &cache,
        &search_dir,
        fingerprint,
        &needle,
    ) {
        return result;
    }
    let events = load_complete(source, true)?;
    Ok(direct_count(events))
}

pub fn turn_ids(source: &Source) -> Result<(Vec<String>, usize), String> {
    match source {
        Source::Codex(path) => codex::turn_ids(path),
        Source::Claude(_) | Source::Devin { .. } | Source::Cursor { .. } | Source::Pi(_) => {
            Ok((Vec::new(), 0))
        }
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
        Ok(OutputText(clip_owned(text, MAX_OUTPUT)))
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
                if first && text.is_empty() {
                    text = part;
                } else {
                    if !first {
                        text.push('\n');
                    }
                    text.push_str(&part);
                }
                first = false;
            }
        }
        Ok(OutputText(clip_owned(text, MAX_OUTPUT)))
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

struct PositionedReader {
    file: std::fs::File,
    buffer: Vec<u8>,
    start: usize,
    end: usize,
    offset: u64,
}

impl PositionedReader {
    fn with_capacity(capacity: usize, file: std::fs::File, offset: u64) -> Self {
        Self {
            file,
            buffer: vec![0; capacity.max(1)],
            start: 0,
            end: 0,
            offset,
        }
    }

    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        if self.start == self.end {
            let count = read_at(&self.file, &mut self.buffer, self.offset)?;
            self.start = 0;
            self.end = count;
            self.offset += count as u64;
        }
        Ok(&self.buffer[self.start..self.end])
    }

    fn consume(&mut self, amount: usize) {
        self.start = (self.start + amount).min(self.end);
    }

    fn get_ref(&self) -> &std::fs::File {
        &self.file
    }
}

#[cfg(unix)]
fn read_at(file: &std::fs::File, buffer: &mut [u8], offset: u64) -> std::io::Result<usize> {
    use std::os::unix::fs::FileExt;

    file.read_at(buffer, offset)
}

#[cfg(windows)]
fn read_at(file: &std::fs::File, buffer: &mut [u8], offset: u64) -> std::io::Result<usize> {
    use std::os::windows::fs::FileExt;

    file.seek_read(buffer, offset)
}

fn scan_file_lines(
    file: std::fs::File,
    mut visit: impl FnMut(&[u8]) -> bool,
) -> std::io::Result<()> {
    let mut reader = PositionedReader::with_capacity(64 * 1024, file, 0);
    let mut committed = 0u64;
    let mut line_buffer = Vec::new();
    loop {
        let line_start = committed;
        let mut scanned = 0usize;
        let mut finished_file = false;
        loop {
            let mut consume = 0usize;
            let mut completed_line = false;
            {
                let buffer = reader.fill_buf()?;
                if buffer.is_empty() {
                    if scanned != 0 {
                        if scanned <= MAX_HISTORY_LINE_BYTES {
                            read_line_at(reader.get_ref(), line_start, scanned, &mut line_buffer)?;
                            if !visit(&line_buffer[..scanned]) {
                                return Ok(());
                            }
                        }
                        committed += scanned as u64;
                    }
                    finished_file = true;
                } else if let Some(index) = memchr::memchr(b'\n', buffer) {
                    consume = index + 1;
                    if scanned == 0 {
                        if consume <= MAX_HISTORY_LINE_BYTES && !visit(&buffer[..consume]) {
                            return Ok(());
                        }
                    } else {
                        let total = scanned + consume;
                        if total <= MAX_HISTORY_LINE_BYTES {
                            read_line_at(reader.get_ref(), line_start, total, &mut line_buffer)?;
                            if !visit(&line_buffer[..total]) {
                                return Ok(());
                            }
                        }
                    }
                    committed += scanned as u64 + consume as u64;
                    completed_line = true;
                } else {
                    consume = buffer.len();
                }
            }
            if consume != 0 {
                reader.consume(consume);
                if !completed_line {
                    scanned += consume;
                }
            }
            if completed_line || finished_file {
                break;
            }
        }
        if finished_file {
            return Ok(());
        }
    }
}

fn lines<T: DeserializeOwned>(
    path: &Path,
    markers: &'static [&'static str],
) -> Result<impl Iterator<Item = T>, String> {
    lines_transformed(path, markers, |_| None)
}

fn lines_transformed<T: DeserializeOwned>(
    path: &Path,
    markers: &'static [&'static str],
    transform: impl Fn(&[u8]) -> Option<Vec<u8>>,
) -> Result<impl Iterator<Item = T>, String> {
    let file = std::fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut reader = PositionedReader::with_capacity(64 * 1024, file, 0);
    let mut committed = 0u64;
    let mut line_buffer = Vec::new();
    let mut finished_file = false;
    Ok(std::iter::from_fn(move || {
        if finished_file {
            return None;
        }
        'lines: loop {
            let line_start = committed;
            let mut scanned = 0usize;
            loop {
                let mut consume = 0usize;
                let mut parsed = None;
                let mut completed_line = false;
                let mut end = false;
                {
                    let buffer = match reader.fill_buf() {
                        Ok(buffer) => buffer,
                        Err(_) => return None,
                    };
                    let parse = |line: &[u8]| {
                        if line.len() > MAX_HISTORY_LINE_BYTES {
                            return None;
                        }
                        let transformed = transform(line);
                        parse_history_line(transformed.as_deref().unwrap_or(line), markers)
                    };
                    if buffer.is_empty() {
                        if scanned != 0 {
                            if scanned <= MAX_HISTORY_LINE_BYTES {
                                if read_line_at(
                                    reader.get_ref(),
                                    line_start,
                                    scanned,
                                    &mut line_buffer,
                                )
                                .is_err()
                                {
                                    return None;
                                }
                                parsed = parse(&line_buffer[..scanned]);
                            }
                            committed += scanned as u64;
                        }
                        finished_file = true;
                        end = true;
                    } else if let Some(index) = memchr::memchr(b'\n', buffer) {
                        consume = index + 1;
                        if scanned == 0 {
                            parsed = parse(&buffer[..consume]);
                        } else {
                            let total = scanned + consume;
                            if total <= MAX_HISTORY_LINE_BYTES {
                                if read_line_at(
                                    reader.get_ref(),
                                    line_start,
                                    total,
                                    &mut line_buffer,
                                )
                                .is_err()
                                {
                                    return None;
                                }
                                parsed = parse(&line_buffer[..total]);
                            }
                        }
                        committed += scanned as u64 + consume as u64;
                        completed_line = true;
                    } else {
                        consume = buffer.len();
                    }
                }
                if consume != 0 {
                    reader.consume(consume);
                    if !completed_line {
                        scanned += consume;
                    }
                }
                if completed_line {
                    if parsed.is_some() {
                        return parsed;
                    }
                    continue 'lines;
                }
                if end {
                    return parsed;
                }
            }
        }
    }))
}

fn read_line_at(
    file: &std::fs::File,
    start: u64,
    len: usize,
    buffer: &mut Vec<u8>,
) -> std::io::Result<()> {
    if buffer.len() < len {
        buffer.resize(len, 0);
    }
    read_exact_at_into(file, start, &mut buffer[..len])
}

fn read_exact_at_into(file: &std::fs::File, start: u64, bytes: &mut [u8]) -> std::io::Result<()> {
    let mut read = 0;
    while read < bytes.len() {
        let count = read_at(file, &mut bytes[read..], start + read as u64)?;
        if count == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "history line changed while it was being read",
            ));
        }
        read += count;
    }
    Ok(())
}

fn read_exact_at(file: &std::fs::File, start: u64, len: usize) -> std::io::Result<Vec<u8>> {
    let mut bytes = vec![0; len];
    read_exact_at_into(file, start, &mut bytes)?;
    Ok(bytes)
}

fn records_since<T: DeserializeOwned>(
    path: &Path,
    start: u64,
    include_unterminated_eof: bool,
    markers: &'static [&'static str],
    transform: impl Fn(&[u8]) -> Option<Vec<u8>>,
    mut emit: impl FnMut(T) -> bool,
) -> Result<(u64, bool), String> {
    let file = std::fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let length = file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
    let remaining = length.saturating_sub(start);
    let capacity = usize::try_from(remaining.clamp(4 * 1024, 64 * 1024)).unwrap_or(64 * 1024);
    let mut reader = PositionedReader::with_capacity(capacity, file, start);
    let mut committed = start;
    let mut line_buffer = Vec::new();
    let mut completed = true;
    let parse = |line: &[u8]| {
        if line.len() > MAX_HISTORY_LINE_BYTES {
            return None;
        }
        let transformed = transform(line);
        parse_history_line(transformed.as_deref().unwrap_or(line), markers)
    };
    'records: loop {
        let line_start = committed;
        let mut scanned = 0usize;
        loop {
            let mut consume = 0;
            let mut newline = false;
            let mut end = false;
            let mut parsed = None;
            {
                let buffer = reader
                    .fill_buf()
                    .map_err(|error| format!("{}: {error}", path.display()))?;
                if buffer.is_empty() {
                    if scanned != 0 && include_unterminated_eof {
                        if scanned <= MAX_HISTORY_LINE_BYTES {
                            read_line_at(reader.get_ref(), line_start, scanned, &mut line_buffer)
                                .map_err(|error| format!("{}: {error}", path.display()))?;
                            parsed = parse(&line_buffer[..scanned]);
                        }
                        committed += scanned as u64;
                    }
                    end = true;
                } else if let Some(index) = memchr::memchr(b'\n', buffer) {
                    consume = index + 1;
                    newline = true;
                    if scanned == 0 {
                        parsed = parse(&buffer[..consume]);
                    } else {
                        let total = scanned + consume;
                        if total <= MAX_HISTORY_LINE_BYTES {
                            read_line_at(reader.get_ref(), line_start, total, &mut line_buffer)
                                .map_err(|error| format!("{}: {error}", path.display()))?;
                            parsed = parse(&line_buffer[..total]);
                        }
                    }
                } else {
                    consume = buffer.len();
                }
            }
            if consume != 0 {
                reader.consume(consume);
                scanned += consume;
            }
            if newline {
                committed += scanned as u64;
                if let Some(record) = parsed
                    && !emit(record)
                {
                    completed = false;
                    break 'records;
                }
                continue 'records;
            }
            if end {
                if let Some(record) = parsed
                    && !emit(record)
                {
                    completed = false;
                }
                break 'records;
            }
        }
    }
    Ok((committed, completed || committed == length))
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
    let mut matched = false;
    let mut fallback = false;
    scan_file_lines(file, |line| {
        match ascii_scan_raw_line(line, &needle) {
            RawLineScan::NoMatch => {}
            RawLineScan::MayMatch => matched = true,
            RawLineScan::Fallback => fallback = true,
        }
        !matched && !fallback
    })
    .ok()?;
    if fallback { None } else { Some(matched) }
}

type LineTransform = fn(&[u8]) -> Option<Vec<u8>>;

fn tail_record<T: DeserializeOwned>(
    bytes: &[u8],
    markers: &'static [&'static str],
    transform: Option<LineTransform>,
) -> Option<T> {
    if bytes.len() > MAX_HISTORY_LINE_BYTES {
        return None;
    }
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
    let mut records = Vec::new();
    let mut scanned = 0u64;
    let mut buffer = vec![0; length.min(TAIL_CHUNK as u64) as usize];
    let mut line_end = length;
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
            let newline_at = position + newline as u64;
            let start = newline_at + 1;
            let len = line_end.saturating_sub(start);
            if len > 0 && len <= MAX_HISTORY_LINE_BYTES as u64 {
                let len =
                    usize::try_from(len).map_err(|error| format!("{}: {error}", path.display()))?;
                let owned;
                let line = if start >= position && line_end <= position + size as u64 {
                    &chunk[(start - position) as usize..(line_end - position) as usize]
                } else {
                    owned = read_exact_at(&file, start, len)
                        .map_err(|error| format!("{}: {error}", path.display()))?;
                    &owned
                };
                if let Some(value) = tail_record(line, markers, transform) {
                    records.push(value);
                }
            }
            line_end = newline_at;
            cursor = newline;
            if records.len() >= LOAD_TAIL_RECORDS {
                break 'chunks;
            }
        }
    }
    if position == 0
        && line_end > 0
        && line_end <= MAX_HISTORY_LINE_BYTES as u64
        && records.len() < LOAD_TAIL_RECORDS
    {
        let len =
            usize::try_from(line_end).map_err(|error| format!("{}: {error}", path.display()))?;
        let line =
            read_exact_at(&file, 0, len).map_err(|error| format!("{}: {error}", path.display()))?;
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

fn scan_header(path: &Path, inspect: impl FnMut(&str) -> bool) -> Option<HeaderEnd> {
    scan_header_from(path, 0, inspect)
}

#[cfg(test)]
thread_local! {
    static HEADER_BYTES_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Reads the header's lines from `start`, which must be the start of a line. Returns nothing if
/// the last line is not complete yet, because `inspect` then saw a line that can still change.
fn scan_header_from(
    path: &Path,
    start: u64,
    mut inspect: impl FnMut(&str) -> bool,
) -> Option<HeaderEnd> {
    let mut file = std::fs::File::open(path).ok()?;
    file.seek(SeekFrom::Start(start)).ok()?;
    let left = HEADER_BYTES.saturating_sub(start);
    let mut reader = BufReader::with_capacity(64 * 1024, file.take(left));
    let mut inspect_line = |line: &[u8]| std::str::from_utf8(line).is_ok_and(&mut inspect);
    let mut fragment = Vec::new();
    let mut offset = start;
    loop {
        let buffer = reader.fill_buf().ok()?;
        if buffer.is_empty() {
            let complete = fragment.is_empty();
            if !complete {
                inspect_line(&fragment);
            }
            let done = offset >= HEADER_BYTES;
            return (done || complete).then_some(HeaderEnd { offset, done });
        }
        let newline = memchr::memchr(b'\n', buffer);
        let consume = newline.map_or(buffer.len(), |newline| newline + 1);
        let chunk = &buffer[..consume];
        let mut go_on = true;
        if newline.is_some() && fragment.is_empty() {
            go_on = inspect_line(chunk);
        } else {
            append_capped(&mut fragment, chunk);
            if newline.is_some() {
                go_on = inspect_line(&fragment);
                fragment.clear();
            }
        }
        reader.consume(consume);
        offset += consume as u64;
        #[cfg(test)]
        HEADER_BYTES_READ.with(|read| read.set(read.get() + consume as u64));
        if !go_on {
            return Some(HeaderEnd { offset, done: true });
        }
    }
}

fn title_from(text: &str) -> Option<String> {
    hl_core::clean_session_title(text)
}

fn clip(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", &text[..end]),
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

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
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

#[derive(Clone, Default)]
struct ToolDetail(Option<String>);

fn meaningful_tool_line(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("//") && !line.starts_with('#'))
        .unwrap_or_default();
    let mut line = line.to_owned();
    if let Some((end, _)) = line.char_indices().nth(160) {
        line.truncate(end);
    }
    line
}

fn tool_detail_from_string(text: String) -> Option<String> {
    match serde_json::from_str::<ToolInput>(&text) {
        Ok(parsed) => parsed.detail().map(|detail| meaningful_tool_line(&detail)),
        Err(_) => match serde_json::from_str::<Value>(&text) {
            Ok(parsed) => value_detail(&parsed).map(|detail| meaningful_tool_line(&detail)),
            Err(_) => Some(meaningful_tool_line(&text)),
        },
    }
}

impl ToolDetail {
    fn from_value(input: &Value) -> Self {
        let detail = match input {
            Value::String(text) => tool_detail_from_string(text.clone()),
            other => value_detail(other).map(|detail| meaningful_tool_line(&detail)),
        };
        Self(detail)
    }
}

impl<'de> Deserialize<'de> for ToolDetail {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct DetailVisitor;

        impl<'de> Visitor<'de> for DetailVisitor {
            type Value = ToolDetail;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("any JSON value")
            }

            fn visit_bool<E>(self, _: bool) -> Result<ToolDetail, E> {
                Ok(ToolDetail(None))
            }

            fn visit_i64<E>(self, _: i64) -> Result<ToolDetail, E> {
                Ok(ToolDetail(None))
            }

            fn visit_u64<E>(self, _: u64) -> Result<ToolDetail, E> {
                Ok(ToolDetail(None))
            }

            fn visit_f64<E>(self, _: f64) -> Result<ToolDetail, E> {
                Ok(ToolDetail(None))
            }

            fn visit_unit<E>(self) -> Result<ToolDetail, E> {
                Ok(ToolDetail(None))
            }

            fn visit_str<E>(self, text: &str) -> Result<ToolDetail, E> {
                Ok(ToolDetail(tool_detail_from_string(text.to_owned())))
            }

            fn visit_string<E>(self, text: String) -> Result<ToolDetail, E> {
                Ok(ToolDetail(tool_detail_from_string(text)))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<ToolDetail, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(ToolDetail(None))
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<ToolDetail, A::Error> {
                let input = ToolInput::deserialize(MapAccessDeserializer::new(map))?;
                Ok(ToolDetail(
                    input.detail().map(|detail| meaningful_tool_line(&detail)),
                ))
            }
        }

        deserializer.deserialize_any(DetailVisitor)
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

fn tool_title(name: &str, detail: &ToolDetail) -> String {
    let title = match detail.0.as_deref().filter(|line| !line.is_empty()) {
        Some(line) => format!("{name}  {line}"),
        None => name.to_owned(),
    };
    clip(&title, 140)
}

fn trim_owned(mut text: String) -> String {
    let start = text.len() - text.trim_start().len();
    let end = text.trim_end().len();
    if start > 0 {
        text.drain(..start);
    }
    text.truncate(end.saturating_sub(start));
    text
}

fn clip_owned(text: String, limit: usize) -> String {
    let mut text = trim_owned(text);
    if let Some((end, _)) = text.char_indices().nth(limit) {
        text.truncate(end);
        text.push('…');
    }
    text
}

#[derive(Default)]
struct Builder {
    events: Vec<AgentEvent>,
    open_turn: bool,
}

impl Builder {
    fn drain_committed(&mut self, preserve_prefix: usize, flush: &mut impl FnMut(AgentEvent)) {
        if self.events.len() > preserve_prefix + 1 {
            let committed = self.events.len() - 1;
            for event in self.events.drain(preserve_prefix..committed) {
                flush(event);
            }
        }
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
        self.assistant_owned(text.to_owned());
    }

    fn assistant_owned(&mut self, text: String) {
        let text = trim_owned(text);
        if text.is_empty() {
            return;
        }
        let text = if matches!(self.events.last(), Some(AgentEvent::TextDelta(_))) {
            format!("\n\n{text}")
        } else {
            text
        };
        self.events.push(AgentEvent::TextDelta(text));
    }

    fn thought(&mut self, text: &str) {
        self.thought_owned(text.to_owned());
    }

    fn thought_owned(&mut self, text: String) {
        let text = if text.contains("**") {
            text.replace("**", "")
        } else {
            text
        };
        let text = trim_owned(text);
        if !text.is_empty() {
            self.events
                .push(AgentEvent::ThoughtDelta(clip_owned(text, MAX_OUTPUT)));
        }
    }

    fn tool(&mut self, id: &str, name: &str, input: &Value) {
        self.tool_detail(id, name, ToolDetail::from_value(input));
    }

    fn tool_detail(&mut self, id: &str, name: &str, detail: ToolDetail) {
        self.events.push(AgentEvent::ToolCall(ToolCall {
            id: ToolCallId::new(id),
            kind: tool_kind(name),
            title: tool_title(name, &detail),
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
    use std::thread;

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
    fn multichunk_history_lines_are_read_once_in_order() {
        let padding = "x".repeat(64 * 1024 + 137);
        let first = format!("{{\"response_item\":{{\"padding\":\"{padding}\"}}}}");
        let second = r#"{"response_item":{"token":"after"}}"#;
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), format!("{first}\n{second}\n")).unwrap();

        let mut scanned = Vec::new();
        scan_file_lines(std::fs::File::open(file.path()).unwrap(), |line| {
            scanned.push(line.to_vec());
            true
        })
        .unwrap();
        assert_eq!(scanned.len(), 2);
        assert_eq!(scanned[0], format!("{first}\n").as_bytes());
        assert_eq!(scanned[1], format!("{second}\n").as_bytes());

        let entries: Vec<Value> = lines(file.path(), &["\"response_item\""])
            .unwrap()
            .collect();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["response_item"]["padding"], padding);
        assert_eq!(entries[1]["response_item"]["token"], "after");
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
            pi: None,
        };
        let found = scan(&stores);
        assert_eq!(found.len(), 12);
        assert_eq!(found[0].native_id, "s11");
        assert_eq!(found[11].native_id, "s0");
    }

    #[test]
    fn codex_cache_tracks_only_the_selected_rollouts_and_refills_after_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let day = dir.path().join("sessions/2026/01/01");
        std::fs::create_dir_all(&day).unwrap();
        let rollout = |i| day.join(format!("rollout-{i:04}.jsonl"));
        let log = r#"{"type":"session_meta","payload":{"id":"old","cwd":"/code"}}"#;
        for i in 0..=PER_STORE {
            std::fs::write(rollout(i), "").unwrap();
        }
        let stores = Stores {
            codex: vec![(
                AccountRef::from_slot(AccountSlot::CodexMain),
                dir.path().to_owned(),
            )],
            ..Stores::default()
        };
        let plan = ScanPlan::new(&stores);
        assert_eq!(plan.codex[0].files.len(), PER_STORE);
        assert_eq!(plan.codex[0].files[0].1, rollout(PER_STORE));
        assert_eq!(plan.codex[0].files[PER_STORE - 1].1, rollout(1));
        let before = plan.key();
        std::fs::write(rollout(0), log).unwrap();
        assert_eq!(ScanPlan::new(&stores).key(), before);
        std::fs::remove_file(rollout(PER_STORE)).unwrap();
        let updated = ScanPlan::new(&stores);
        assert_ne!(updated.key(), before);
        assert_eq!(updated.read(None)[0].native_id, "old");
    }

    #[test]
    fn cached_claude_and_pi_scans_follow_changed_logs_and_skip_subagents() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("projects/code");
        let pi = dir.path().join("pi");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&pi).unwrap();
        let stores = Stores {
            claude: vec![(
                AccountRef::from_slot(AccountSlot::ClaudeMain),
                dir.path().to_owned(),
            )],
            pi: Some((AccountRef::from_slot(AccountSlot::PiMain), pi.clone())),
            ..Stores::default()
        };
        let cache = dir.path().join("cache");
        let claude = project.join("main.jsonl");
        let session = pi.join("thread.jsonl");
        let claude_log = r#"{"type":"user","cwd":"/code","message":{"content":"hello"}}"#;
        let pi_log = r#"{"type":"session","id":"pi","cwd":"/code"}"#;
        std::fs::write(&claude, claude_log).unwrap();
        std::fs::write(&session, pi_log).unwrap();
        let first = scan_cached(&stores, &cache);
        assert_eq!(first.len(), 2);
        let before = ScanPlan::new(&stores).key();
        std::fs::write(project.join("agent-child.jsonl"), claude_log).unwrap();
        assert_eq!(ScanPlan::new(&stores).key(), before);
        std::fs::write(
            &claude,
            format!("{claude_log}\n{{\"type\":\"custom-title\",\"customTitle\":\"Renamed\"}}"),
        )
        .unwrap();
        let second = scan_cached(&stores, &cache);
        assert_eq!(second[0].title, "Renamed");
        assert_eq!(second[1], first[1]);
        std::fs::write(
            session,
            format!("{pi_log}\n{{\"type\":\"session_info\",\"name\":\"New name\"}}"),
        )
        .unwrap();
        let third = scan_cached(&stores, &cache);
        assert_eq!(third[1].title, "New name");
        assert_eq!(third, scan(&stores));
    }

    fn append(path: &Path, text: &str) {
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(text.as_bytes()).unwrap();
    }

    fn header_bytes_read<T>(work: impl FnOnce() -> T) -> (T, u64) {
        HEADER_BYTES_READ.with(|read| read.set(0));
        let result = work();
        (result, HEADER_BYTES_READ.with(std::cell::Cell::get))
    }

    #[test]
    fn a_grown_claude_log_is_read_only_from_where_the_last_scan_ended() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("projects/code");
        std::fs::create_dir_all(&project).unwrap();
        let log = project.join("main.jsonl");
        let stores = Stores {
            claude: vec![(
                AccountRef::from_slot(AccountSlot::ClaudeMain),
                dir.path().to_owned(),
            )],
            ..Stores::default()
        };
        let cache = dir.path().join("cache");
        let filler = format!(
            "{{\"type\":\"assistant\",\"message\":{{\"content\":\"{}\"}}}}\n",
            "x".repeat(1000)
        );
        let start = format!(
            "{{\"type\":\"user\",\"cwd\":\"/code\",\"message\":{{\"content\":\"hello\"}}}}\n{}",
            filler.repeat(500)
        );
        std::fs::write(&log, &start).unwrap();
        let (found, read) = header_bytes_read(|| scan_cached(&stores, &cache));
        assert_eq!(found[0].title, "hello");
        assert_eq!(read, start.len() as u64);

        // Each step has the title it leads to. The last one goes back to the generated title.
        for (line, title) in [
            (filler.as_str(), "hello"),
            (
                "{\"type\":\"ai-title\",\"aiTitle\":\"Made up\"}\n",
                "Made up",
            ),
            (
                "{\"type\":\"custom-title\",\"customTitle\":\"Chosen\"}\n",
                "Chosen",
            ),
            (
                "{\"type\":\"custom-title\",\"customTitle\":\"\"}\n",
                "Made up",
            ),
        ] {
            append(&log, line);
            let (found, read) = header_bytes_read(|| scan_cached(&stores, &cache));
            assert_eq!(found[0].title, title);
            assert_eq!(found, scan(&stores));
            assert_eq!(read, line.len() as u64);
        }

        // Past the limit, no line can change the header.
        append(&log, &filler.repeat(2000));
        assert_eq!(scan_cached(&stores, &cache), scan(&stores));
        append(
            &log,
            "{\"type\":\"custom-title\",\"customTitle\":\"Too late\"}\n",
        );
        let (found, read) = header_bytes_read(|| scan_cached(&stores, &cache));
        assert_eq!(read, 0);
        assert_eq!(found, scan(&stores));

        // Another log took its place.
        let other = start.replace("hello", "other") + &filler.repeat(3000);
        std::fs::write(&log, other).unwrap();
        let (found, read) = header_bytes_read(|| scan_cached(&stores, &cache));
        assert_eq!(found[0].title, "other");
        assert_eq!(read, HEADER_BYTES);
    }

    #[test]
    fn an_incomplete_last_line_is_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("projects/code");
        std::fs::create_dir_all(&project).unwrap();
        let log = project.join("main.jsonl");
        let stores = Stores {
            claude: vec![(
                AccountRef::from_slot(AccountSlot::ClaudeMain),
                dir.path().to_owned(),
            )],
            ..Stores::default()
        };
        let cache = dir.path().join("cache");
        std::fs::write(
            &log,
            "{\"type\":\"user\",\"cwd\":\"/code\",\"message\":{\"content\":\"hello\"}}\n{\"type\":\"custom-title\",\"custom",
        )
        .unwrap();
        assert_eq!(scan_cached(&stores, &cache)[0].title, "hello");
        append(&log, "Title\":\"Renamed\"}");
        assert_eq!(scan_cached(&stores, &cache)[0].title, "Renamed");
        // The line was not finished, and what follows makes it invalid.
        append(&log, "}\n");
        let found = scan_cached(&stores, &cache);
        assert_eq!(found[0].title, "hello");
        assert_eq!(found, scan(&stores));
    }

    #[test]
    fn a_grown_codex_log_with_a_complete_header_is_not_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let day = dir.path().join("sessions/2026/01/01");
        std::fs::create_dir_all(&day).unwrap();
        let log = day.join("rollout-2026-01-01T00-00-00.jsonl");
        let meta = "{\"type\":\"session_meta\",\"payload\":{\"id\":\"s0\",\"cwd\":\"/code\"}}\n";
        std::fs::write(&log, format!("{meta}{}", codex_turn(0))).unwrap();
        let stores = Stores {
            codex: vec![(
                AccountRef::from_slot(AccountSlot::CodexMain),
                dir.path().to_owned(),
            )],
            ..Stores::default()
        };
        let cache = dir.path().join("cache");
        assert_eq!(scan_cached(&stores, &cache)[0].title, "question 0");
        append(&log, &codex_turn(1));
        let (found, read) = header_bytes_read(|| scan_cached(&stores, &cache));
        assert_eq!(read, 0);
        assert_eq!(found, scan(&stores));
    }

    #[test]
    fn a_full_header_cache_keeps_the_listed_logs_and_the_newest_others() {
        let entry = |modified_secs, used| CachedHeaderEntry {
            fingerprint: FileFingerprint {
                len: 1,
                modified_secs,
                modified_nanos: 0,
            },
            header: CachedHeader::Claude {
                cwd: "/code".into(),
                title: None,
                titles: None,
            },
            prefix: None,
            used,
        };
        let mut file = HeaderScanCacheFile::default();
        // The listed log comes first in the map and is the oldest.
        for (key, modified, used) in [("a", 1, true), ("b", 3, false), ("c", 2, false)] {
            file.entries.insert(key.into(), entry(modified, used));
        }
        file.trim(2);
        assert_eq!(file.entries.keys().collect::<Vec<_>>(), ["a", "b"]);
        file.trim(0);
        assert_eq!(file.entries.keys().collect::<Vec<_>>(), ["a"]);
    }

    #[test]
    fn header_caches_from_before_prefixes_still_load() {
        let file: HeaderScanCacheFile = serde_json::from_str(
            r#"{"entries":{"claude:x":{"fingerprint":{"len":1,"modified_secs":2,"modified_nanos":3},"header":{"kind":"claude","cwd":"/code","title":"t"}}}}"#,
        )
        .unwrap();
        assert!(file.entries["claude:x"].prefix.is_none());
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
            pi: None,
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
            pi: None,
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
        let file = std::fs::File::options().write(true).open(&path).unwrap();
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
            pi: None,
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
            pi: None,
        };
        let before = ScanPlan::new(&stores).key();
        std::fs::write(dir.path().join("sessions.db-wal"), "committed chat").unwrap();
        assert_ne!(ScanPlan::new(&stores).key(), before);
    }

    fn codex_turn(index: usize) -> String {
        format!(
            concat!(
                "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"question {index}\"}}]}}}}\n",
                "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"answer {index}\"}}]}}}}\n"
            ),
            index = index
        )
    }

    #[test]
    fn cached_event_headers_validate_file_fingerprints() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        std::fs::write(&transcript, codex_turn(0)).unwrap();
        let source = Source::Codex(transcript.clone());
        let cache_dir = dir.path().join("cache");
        let events = load_cached_complete(&source, &cache_dir, true).unwrap();
        assert!(!events.is_empty());
        assert!(cached_events_fresh(&source, &cache_dir, true));
        std::fs::write(&transcript, format!("{}\n", codex_turn(0))).unwrap();
        assert!(!cached_events_fresh(&source, &cache_dir, true));
    }

    #[test]
    fn appended_codex_history_matches_a_full_reparse() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        std::fs::write(&transcript, format!("{}{}", codex_turn(0), codex_turn(1))).unwrap();
        let source = Source::Codex(transcript.clone());
        let cache_dir = dir.path().join("cache");
        let initial = load_cached_complete(&source, &cache_dir, true).unwrap();
        assert!(!initial.is_empty());
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        writeln!(file, "{}", codex_turn(2)).unwrap();
        drop(file);
        assert_eq!(
            load_cached_complete(&source, &cache_dir, true).unwrap(),
            load_complete(&source, true).unwrap()
        );
    }

    #[test]
    fn cached_pages_return_only_the_append_delta_for_a_valid_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        std::fs::write(&transcript, codex_turn(0)).unwrap();
        let source = Source::Codex(transcript.clone());
        let cache_dir = dir.path().join("cache");
        let first = load_cached_page(&source, &cache_dir, true, None).unwrap();
        assert!(first.reset);
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        writeln!(file, "{}", codex_turn(1)).unwrap();
        drop(file);
        let second = load_cached_page(
            &source,
            &cache_dir,
            true,
            Some(HistoryCursor {
                seq: first.next_seq,
                hash: first.cursor_hash,
            }),
        )
        .unwrap();
        let full = load_complete(&source, true).unwrap();
        assert!(!second.reset);
        assert_eq!(second.base_seq, first.next_seq);
        assert_eq!(second.events, full[first.next_seq as usize..]);
        assert_eq!(second.next_seq as usize, full.len() - 1);
    }

    #[test]
    fn appended_assistant_output_continues_the_open_turn() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        let user = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"question"}]}}"#;
        let assistant = |text: &str| {
            format!(
                "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"{text}\"}}]}}}}"
            )
        };
        std::fs::write(&transcript, format!("{user}\n{}\n", assistant("part one"))).unwrap();
        let source = Source::Codex(transcript.clone());
        let cache_dir = dir.path().join("cache");
        let first = load_cached_page(&source, &cache_dir, true, None).unwrap();
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        writeln!(file, "{}", assistant("part two")).unwrap();
        drop(file);
        let second = load_cached_page(
            &source,
            &cache_dir,
            true,
            Some(HistoryCursor {
                seq: first.next_seq,
                hash: first.cursor_hash,
            }),
        )
        .unwrap();
        assert!(!second.reset);
        assert!(first.speculative_tail);
        assert!(second.speculative_tail);
        let mut combined = first.events;
        combined.pop();
        combined.extend(second.events);
        assert_eq!(combined, load_complete(&source, true).unwrap());
    }

    #[test]
    fn appended_claude_history_matches_a_full_reparse() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        let user = |text: &str| {
            format!(
                "{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"{text}\"}}]}}}}"
            )
        };
        let assistant = |text: &str| {
            format!(
                "{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"{text}\"}}]}}}}"
            )
        };
        std::fs::write(
            &transcript,
            format!("{}\n{}\n", user("question"), assistant("answer")),
        )
        .unwrap();
        let source = Source::Claude(transcript.clone());
        let cache_dir = dir.path().join("cache");
        let first = load_cached_page(&source, &cache_dir, true, None).unwrap();
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        writeln!(file, "{}", user("follow up")).unwrap();
        writeln!(file, "{}", assistant("next answer")).unwrap();
        drop(file);
        let second = load_cached_page(
            &source,
            &cache_dir,
            true,
            Some(HistoryCursor {
                seq: first.next_seq,
                hash: first.cursor_hash,
            }),
        )
        .unwrap();
        assert!(!second.reset);
        let mut combined = first.events;
        if first.speculative_tail {
            combined.pop();
        }
        combined.extend(second.events);
        assert_eq!(combined, load_complete(&source, true).unwrap());
    }

    #[test]
    fn cached_range_pages_return_the_requested_prefix_window() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        std::fs::write(
            &transcript,
            format!(
                "{}{}{}{}",
                codex_turn(0),
                codex_turn(1),
                codex_turn(2),
                codex_turn(3)
            ),
        )
        .unwrap();
        let source = Source::Codex(transcript);
        let cache_dir = dir.path().join("cache");
        let first = load_cached_page(&source, &cache_dir, true, None).unwrap();
        let cursor = HistoryCursor {
            seq: first.next_seq,
            hash: first.cursor_hash,
        };
        let page = load_cached_range_page(&source, &cache_dir, true, cursor, 6, 3).unwrap();
        assert!(!page.reset);
        assert!(!page.speculative_tail);
        assert_eq!(page.base_seq, 3);
        assert_eq!(page.next_seq, cursor.seq);
        let full = load_complete(&source, true).unwrap();
        assert_eq!(page.events, full[3..6]);

        let invalid = load_cached_range_page(
            &source,
            &cache_dir,
            true,
            HistoryCursor {
                seq: cursor.seq,
                hash: 0,
            },
            6,
            3,
        )
        .unwrap();
        assert!(invalid.reset);
        assert_eq!(invalid.events, full);
    }

    #[test]
    fn journal_incrementally_accepts_a_completed_partial_line() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        let record = codex_turn(0);
        let split = record.len() / 2;
        std::fs::write(&transcript, &record[..split]).unwrap();
        let source = Source::Codex(transcript.clone());
        let cache_dir = dir.path().join("cache");
        let first = load_cached_page(&source, &cache_dir, true, None).unwrap();
        assert!(first.events.len() < 3);
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        file.write_all(&record.as_bytes()[split..]).unwrap();
        drop(file);
        let second = load_cached_page(&source, &cache_dir, true, None).unwrap();
        assert_eq!(second.events, load_complete(&source, true).unwrap());
    }

    #[test]
    fn journal_lock_excludes_other_threads_on_the_same_cache() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let held = lock_journal(&cache).unwrap();
        let entered = AtomicBool::new(false);
        thread::scope(|scope| {
            let waiter = scope.spawn(|| {
                let _lock = lock_journal(&cache).unwrap();
                entered.store(true, Ordering::SeqCst);
            });
            thread::sleep(std::time::Duration::from_millis(100));
            assert!(!entered.load(Ordering::SeqCst));
            drop(held);
            waiter.join().unwrap();
        });
        assert!(entered.load(Ordering::SeqCst));
    }

    #[test]
    fn forward_pages_chunk_large_reconnect_deltas() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        std::fs::write(&transcript, codex_turn(0)).unwrap();
        let source = Source::Codex(transcript.clone());
        let cache_dir = dir.path().join("cache");
        let first = load_cached_page(&source, &cache_dir, true, None).unwrap();
        let mut cursor = HistoryCursor {
            seq: first.next_seq,
            hash: first.cursor_hash,
        };
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        write!(file, "{}{}{}", codex_turn(1), codex_turn(2), codex_turn(3)).unwrap();
        drop(file);

        let chunk = load_cached_forward_page(&source, &cache_dir, true, cursor, 4).unwrap();
        assert!(!chunk.reset);
        assert!(chunk.has_more);
        assert_eq!(chunk.events.len(), 4);
        assert!(!chunk.speculative_tail);
        assert_eq!(chunk.next_seq, cursor.seq + 4);
        let cache = journal_cache_path(&source, &cache_dir, true).unwrap();
        let image = read_journal_image(&cache).unwrap();
        assert!(image.header.parsed_offset < std::fs::metadata(&transcript).unwrap().len());
        cursor = HistoryCursor {
            seq: chunk.next_seq,
            hash: chunk.cursor_hash,
        };
        let rest = load_cached_forward_page(&source, &cache_dir, true, cursor, 100).unwrap();
        assert!(!rest.has_more);
        assert!(rest.speculative_tail);

        let mut combined = first.events;
        combined.pop();
        combined.extend(chunk.events);
        combined.extend(rest.events);
        assert_eq!(combined, load_complete(&source, true).unwrap());
    }

    #[test]
    fn exact_chunk_boundaries_still_refresh_appended_history() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        std::fs::write(&transcript, codex_turn(0)).unwrap();
        let source = Source::Codex(transcript.clone());
        let cache_dir = dir.path().join("cache");
        let first = load_cached_page(&source, &cache_dir, true, None).unwrap();
        let first_cursor = HistoryCursor {
            seq: first.next_seq,
            hash: first.cursor_hash,
        };

        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        write!(file, "{}", codex_turn(1)).unwrap();
        drop(file);
        let second = load_cached_page(&source, &cache_dir, true, Some(first_cursor)).unwrap();
        let second_cursor = HistoryCursor {
            seq: second.next_seq,
            hash: second.cursor_hash,
        };
        let turn_events = second_cursor.seq - first_cursor.seq;

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        write!(file, "{}", codex_turn(2)).unwrap();
        drop(file);
        let chunk =
            load_cached_forward_page(&source, &cache_dir, true, first_cursor, turn_events as u32)
                .unwrap();
        assert_eq!(chunk.next_seq, second_cursor.seq);
        assert_eq!(chunk.events.len(), turn_events as usize);
        assert!(!chunk.speculative_tail);
        assert!(chunk.has_more);

        let final_chunk =
            load_cached_forward_page(&source, &cache_dir, true, second_cursor, turn_events as u32)
                .unwrap();
        assert_eq!(final_chunk.events.len(), turn_events as usize + 1);
        assert!(!final_chunk.has_more);
        assert!(final_chunk.speculative_tail);
        assert!(
            final_chunk
                .events
                .iter()
                .any(|event| matches!(event, AgentEvent::TurnEnded(StopReason::EndTurn)))
        );
        let final_cursor = HistoryCursor {
            seq: final_chunk.next_seq,
            hash: final_chunk.cursor_hash,
        };
        let rest = load_cached_forward_page(&source, &cache_dir, true, final_cursor, 100).unwrap();
        assert!(!rest.has_more);
        assert!(rest.events.is_empty());
    }

    #[test]
    fn every_forward_chunk_size_reassembles_the_same_history() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        std::fs::write(&transcript, codex_turn(0)).unwrap();
        let source = Source::Codex(transcript.clone());
        let initial_cache = dir.path().join("initial-cache");
        let initial = load_cached_page(&source, &initial_cache, true, None).unwrap();
        let initial_cursor = HistoryCursor {
            seq: initial.next_seq,
            hash: initial.cursor_hash,
        };

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        for turn in 1..9 {
            write!(file, "{}", codex_turn(turn)).unwrap();
        }
        drop(file);

        let expected = load_cached_complete(&source, &dir.path().join("full-cache"), true).unwrap()
            [initial_cursor.seq as usize..]
            .to_vec();
        assert!(expected.len() > 12);
        for chunk in 1..=7 {
            let cache_dir = dir.path().join(format!("cache-{chunk}"));
            let mut cursor = initial_cursor;
            let mut actual = Vec::new();
            for _ in 0..100 {
                let page =
                    load_cached_forward_page(&source, &cache_dir, true, cursor, chunk).unwrap();
                assert!(
                    !page.events.is_empty() || !page.has_more,
                    "chunk size {chunk} stalled at sequence {}",
                    cursor.seq
                );
                actual.extend(page.events);
                cursor = HistoryCursor {
                    seq: page.next_seq,
                    hash: page.cursor_hash,
                };
                if !page.has_more {
                    break;
                }
            }
            assert_eq!(actual, expected, "chunk size {chunk}");
        }
    }

    #[test]
    fn every_backward_chunk_size_reassembles_the_same_history() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        let mut text = String::new();
        for turn in 0..9 {
            text.push_str(&codex_turn(turn));
        }
        std::fs::write(&transcript, text).unwrap();
        let source = Source::Codex(transcript.clone());

        let warm = ensure_history_tail_page(&source, &dir.path().join("warm-cache"), true)
            .unwrap()
            .unwrap();
        let cursor = HistoryCursor {
            seq: warm.next_seq,
            hash: warm.cursor_hash,
        };
        let expected = load_cached_complete(&source, &dir.path().join("full-cache"), true).unwrap();
        assert!(expected.len() > 12);
        for chunk in 1..=7 {
            let cache_dir = dir.path().join(format!("backward-cache-{chunk}"));
            let mut before_seq = cursor.seq;
            let mut chunks = Vec::new();
            for _ in 0..100 {
                let page =
                    load_cached_range_page(&source, &cache_dir, true, cursor, before_seq, chunk)
                        .unwrap();
                assert!(!page.events.is_empty() || page.base_seq == 0);
                chunks.insert(0, page.events);
                before_seq = page.base_seq;
                if before_seq == 0 {
                    break;
                }
            }
            assert_eq!(before_seq, 0, "chunk size {chunk}");
            let actual: Vec<_> = chunks.into_iter().flatten().collect();
            assert_eq!(actual, expected, "chunk size {chunk}");
        }
    }

    #[test]
    fn cached_pages_reset_when_the_cursor_no_longer_matches() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        std::fs::write(&transcript, codex_turn(0)).unwrap();
        let source = Source::Codex(transcript.clone());
        let cache_dir = dir.path().join("cache");
        let first = load_cached_page(&source, &cache_dir, true, None).unwrap();
        std::fs::write(&transcript, codex_turn(1)).unwrap();
        assert!(!cached_events_fresh(&source, &cache_dir, true));
        let second = load_cached_page(
            &source,
            &cache_dir,
            true,
            Some(HistoryCursor {
                seq: first.next_seq,
                hash: first.cursor_hash,
            }),
        )
        .unwrap();
        assert!(second.reset);
        assert_eq!(second.base_seq, 0);
        assert_eq!(second.events, load_complete(&source, true).unwrap());
    }

    #[test]
    fn bounded_loads_use_the_tail_once_a_file_is_large() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        let filler = format!(
            "{}\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"filler"}]}}"#
        )
        .repeat(LOAD_TAIL_RECORDS * 2);
        std::fs::write(
            &transcript,
            format!("{}{}{}", codex_turn(0), filler, codex_turn(1)),
        )
        .unwrap();
        assert!(std::fs::metadata(&transcript).unwrap().len() > LOAD_TAIL_MIN_BYTES);

        let events = load(&Source::Codex(transcript)).unwrap();
        assert!(
            events.iter().any(
                |event| matches!(event, AgentEvent::UserMessage(text) if text == "question 1")
            )
        );
        assert!(
            !events.iter().any(
                |event| matches!(event, AgentEvent::UserMessage(text) if text == "question 0")
            )
        );
    }

    #[test]
    fn backward_tail_loads_never_exceed_the_record_cap() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        let record = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"filler"}]}}"#,
            "\n"
        );
        std::fs::write(&transcript, record.repeat(LOAD_TAIL_RECORDS * 2)).unwrap();
        assert!(std::fs::metadata(&transcript).unwrap().len() > TAIL_CHUNK as u64);
        let records: Vec<Value> = tail_values(&transcript, &["\"response_item\""], None)
            .unwrap()
            .unwrap();
        assert_eq!(records.len(), LOAD_TAIL_RECORDS);
    }

    #[test]
    fn journal_appends_truncate_crash_debris_before_replaying_new_history() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        std::fs::write(&transcript, codex_turn(0)).unwrap();
        let source = Source::Codex(transcript.clone());
        let cache_dir = dir.path().join("cache");
        load_cached_page(&source, &cache_dir, true, None).unwrap();

        let cache = journal_cache_path(&source, &cache_dir, true).unwrap();
        use std::io::Write as _;
        let mut journal = std::fs::OpenOptions::new()
            .append(true)
            .open(journal_events_path(&cache))
            .unwrap();
        journal.write_all(b"partial-event-crash-debris").unwrap();
        drop(journal);
        let mut source_file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        write!(source_file, "{}", codex_turn(1)).unwrap();
        drop(source_file);

        let page = load_cached_page(&source, &cache_dir, true, None).unwrap();
        assert_eq!(page.events, load(&source).unwrap());
    }

    #[test]
    fn corrupt_journal_events_fall_back_to_the_source_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        let contents = (0..100).map(codex_turn).collect::<String>();
        std::fs::write(&transcript, contents).unwrap();
        let source = Source::Codex(transcript);
        let cache_dir = dir.path().join("cache");
        load_cached_page(&source, &cache_dir, true, None).unwrap();

        let cache = journal_cache_path(&source, &cache_dir, true).unwrap();
        let image = read_journal_image(&cache).unwrap();
        use std::io::{Seek as _, Write as _};
        let events_path = journal_events_path(&cache);
        let bytes = std::fs::read(&events_path).unwrap();
        let needle = b"answer 99";
        let corrupt_at = bytes
            .windows(needle.len())
            .position(|window| window == needle)
            .expect("journal event text")
            + 1;
        assert!(corrupt_at < image.header.index_offset as usize);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(&events_path)
            .unwrap();
        file.seek(SeekFrom::Start(corrupt_at as u64)).unwrap();
        file.write_all(&[bytes[corrupt_at] ^ 1]).unwrap();
        drop(file);

        let page = load_cached_page(&source, &cache_dir, true, None).unwrap();
        assert_eq!(page.events, load(&source).unwrap());
        assert!(
            ensure_history_tail_page(&source, &cache_dir, true)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn fresh_journal_tail_pages_do_not_materialize_the_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        let contents = (0..700).map(codex_turn).collect::<String>();
        std::fs::write(&transcript, contents).unwrap();
        let source = Source::Codex(transcript);
        let cache_dir = dir.path().join("cache");
        let full = load_cached_page(&source, &cache_dir, true, None).unwrap();

        let tail = ensure_history_tail_page(&source, &cache_dir, true)
            .unwrap()
            .unwrap();
        assert!(tail.reset);
        assert!(tail.base_seq > 0);
        assert_eq!(tail.next_seq, full.next_seq);
        assert_eq!(tail.cursor_hash, full.cursor_hash);
        assert!(tail.events.len() <= MAX_EVENTS + 1);
        assert!(tail.events.len() < full.events.len());
    }

    #[test]
    fn limited_forward_resets_only_read_the_current_tail() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        std::fs::write(&transcript, codex_turn(0)).unwrap();
        let source = Source::Codex(transcript.clone());
        let cache_dir = dir.path().join("cache");
        let first = load_cached_page(&source, &cache_dir, true, None).unwrap();
        let rewritten = (1..8).map(codex_turn).collect::<String>();
        std::fs::write(&transcript, rewritten).unwrap();

        let page = load_cached_forward_page(
            &source,
            &cache_dir,
            true,
            HistoryCursor {
                seq: first.next_seq,
                hash: first.cursor_hash,
            },
            4,
        )
        .unwrap();
        assert!(page.reset);
        assert_eq!(page.base_seq + 4, page.next_seq);
        assert!(page.events.len() <= 5);
        assert!(page.events.len() < load_complete(&source, true).unwrap().len());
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
            "re\u{301}sume\u{301} parser",
            "missing token",
        ] {
            assert_eq!(
                count_matches_cached(&source, dir.path(), query, None).unwrap(),
                events
                    .iter()
                    .filter(|event| event_matches_search(event, query))
                    .count(),
                "{query}"
            );
            assert_eq!(
                count_matches_cached(&source, dir.path(), query, None).unwrap(),
                events
                    .iter()
                    .filter(|event| event_matches_search(event, query))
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
        fn title(name: &str, input: &Value) -> String {
            tool_title(name, &ToolDetail::from_value(input))
        }
        assert_eq!(
            title(
                "shell",
                &serde_json::json!({"command":"echo hi","extra":"ignored"})
            ),
            "shell  echo hi"
        );
        let encoded = serde_json::to_string(
            &serde_json::json!({"command":["echo","hi"],"extra":"x".repeat(2048)}),
        )
        .unwrap();
        assert_eq!(title("shell", &Value::String(encoded)), "shell  echo hi");
        let positional =
            serde_json::to_string(&serde_json::json!(["a", "b", "c", "d", "e", "f", "g", "h"]))
                .unwrap();
        assert_eq!(title("shell", &Value::String(positional)), "shell");
        assert_eq!(
            title("shell", &Value::String("not json".into())),
            "shell  not json"
        );
        assert_eq!(
            title("shell", &Value::String("\"inner\"".into())),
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
        if cfg!(target_os = "macos") {
            assert_eq!(
                project_id(Path::new("/tmp/e\u{301}")),
                project_id(Path::new("/tmp/\u{e9}"))
            );
            assert_ne!(
                legacy_project_id(Path::new("/tmp/e\u{301}")),
                project_id(Path::new("/tmp/\u{e9}"))
            );
            assert_eq!(
                legacy_project_id(Path::new("/tmp/project")),
                project_id(Path::new("/tmp/project"))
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
        assert!(matches!(&events[0], AgentEvent::UserMessage(_)));
        assert!(
            !events.iter().any(
                |event| matches!(event, AgentEvent::UserMessage(text) if text == "question 0")
            )
        );
        assert!(matches!(events.last(), Some(AgentEvent::TurnEnded(_))));
    }

    #[test]
    fn search_cache_header_checksum_rejects_torn_writes() {
        let header = SearchCacheHeader {
            len: 123,
            modified_secs: 456,
            modified_nanos: 789,
            stable: true,
            open_turn: false,
            parsed_offset: 123,
            events: 3,
            head_hash: 11,
            boundary_hash: 13,
            tail_offset: SEARCH_CACHE_HEADER as u64 + 17,
            filter: [0xaa; SEARCH_FILTER_BYTES],
        };
        let mut encoded = encode_search_header(&header);
        assert!(decode_search_header(&encoded.clone().try_into().unwrap()).is_some());
        let last = encoded.len() - 1;
        encoded[last] ^= 1;
        assert!(decode_search_header(&encoded.try_into().unwrap()).is_none());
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
    fn truncated_search_cache_entries_are_rejected_before_scanning() {
        let directory = tempfile::tempdir().unwrap();
        let cache = directory.path().join("search.cache");
        let needle = b"needle";
        let entry_len = needle.len() + 128;
        let header = SearchCacheHeader {
            len: 123,
            modified_secs: 456,
            modified_nanos: 789,
            stable: true,
            open_turn: false,
            parsed_offset: 123,
            events: 1,
            head_hash: 11,
            boundary_hash: 13,
            tail_offset: SEARCH_CACHE_HEADER as u64 + 4 + entry_len as u64,
            filter: [0xff; SEARCH_FILTER_BYTES],
        };
        let mut bytes = encode_search_header(&header);
        bytes.extend_from_slice(&(entry_len as u32).to_le_bytes());
        bytes.extend_from_slice(needle);
        std::fs::write(&cache, bytes).unwrap();
        let mut file = std::fs::File::open(&cache).unwrap();
        assert_eq!(count_search_cache_entries(&mut file, &header, needle), None);
    }

    #[test]
    fn streamed_search_cache_skips_matched_entry_remainders_without_losing_position() {
        let needle = b"needle";
        let matched = [b"needle".as_slice(), &[b'x'; 129]].concat();
        let unmatched = vec![b'y'; 41];
        let mut bytes = Vec::new();
        for entry in [&matched, &unmatched] {
            bytes.extend_from_slice(&(entry.len() as u32).to_le_bytes());
            bytes.extend_from_slice(entry);
        }
        let entries_len = bytes.len();
        bytes.push(b'!');
        let mut cursor = std::io::Cursor::new(bytes);
        let mut reader = BufReader::with_capacity(16, &mut cursor);
        assert_eq!(
            count_search_entries(&mut reader, 2, needle),
            Some((1, entries_len as u64))
        );
        let mut trailing = [0];
        reader.read_exact(&mut trailing).unwrap();
        assert_eq!(trailing, [b'!']);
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
    fn cached_history_search_counts_the_closing_turn_event() {
        let directory = tempfile::tempdir().unwrap();
        let transcript = directory.path().join("rollout.jsonl");
        std::fs::write(
            &transcript,
            "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"hello\"}]}}\n",
        )
        .unwrap();
        let source = Source::Codex(transcript);
        assert_eq!(
            count_matches_cached(&source, directory.path(), "", None),
            Ok(2)
        );
        assert_eq!(
            count_matches_cached(&source, directory.path(), "", None),
            Ok(2)
        );
    }

    #[test]
    fn cached_history_search_includes_an_unterminated_final_record() {
        let directory = tempfile::tempdir().unwrap();
        let transcript = directory.path().join("rollout.jsonl");
        std::fs::write(
            &transcript,
            "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"find the final-token\"}]}}",
        )
        .unwrap();
        assert_eq!(
            count_matches_cached(
                &Source::Codex(transcript),
                directory.path(),
                "final-token",
                None,
            ),
            Ok(1)
        );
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

    #[test]
    fn cold_search_streaming_includes_final_record_with_and_without_trailing_newline() {
        let cases = [
            (
                "codex",
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"first-line-token"}]}}"#,
                r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"final-eof-token"}]}}"#,
            ),
            (
                "claude",
                r#"{"type":"user","message":{"content":"first-line-token"}}"#,
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"final-eof-token"}]}}"#,
            ),
        ];

        for (kind, first_line, final_line) in cases {
            for trailing_newline in [true, false] {
                let directory = tempfile::tempdir().unwrap();
                let transcript = directory.path().join(format!("{kind}.jsonl"));
                let mut body = format!("{first_line}\n{final_line}");
                if trailing_newline {
                    body.push('\n');
                }
                std::fs::write(&transcript, body).unwrap();
                let source = match kind {
                    "codex" => Source::Codex(transcript.clone()),
                    "claude" => Source::Claude(transcript.clone()),
                    _ => unreachable!(),
                };
                let cache_root = directory.path().join("cache");
                let expected = load_complete(&source, true).unwrap();

                for query in ["final-eof-token", "first-line-token", "absent-token"] {
                    let expected_count = expected
                        .iter()
                        .filter(|event| event_matches_search(event, query))
                        .count();
                    assert_eq!(
                        count_matches_cached(&source, &cache_root, query, None),
                        Ok(expected_count),
                        "{kind} trailing_newline={trailing_newline} cold query={query}"
                    );
                }

                let cache_file = cache_root
                    .join("history-search-events")
                    .join(search_cache_key(kind, &transcript));
                assert!(
                    cache_file.exists(),
                    "{kind} trailing_newline={trailing_newline} cache file should exist"
                );

                for query in ["final-eof-token", "first-line-token", "absent-token"] {
                    let expected_count = expected
                        .iter()
                        .filter(|event| event_matches_search(event, query))
                        .count();
                    assert_eq!(
                        count_matches_cached(&source, &cache_root, query, None),
                        Ok(expected_count),
                        "{kind} trailing_newline={trailing_newline} cached query={query}"
                    );
                }
            }

            let directory = tempfile::tempdir().unwrap();
            let transcript = directory.path().join(format!("{kind}-truncated.jsonl"));
            let truncated = &final_line[..final_line.len() / 2];
            std::fs::write(&transcript, format!("{first_line}\n{truncated}")).unwrap();
            let source = match kind {
                "codex" => Source::Codex(transcript.clone()),
                "claude" => Source::Claude(transcript.clone()),
                _ => unreachable!(),
            };
            let cache_root = directory.path().join("cache");
            assert_eq!(
                count_matches_cached(&source, &cache_root, "first-line-token", None),
                Ok(1),
                "{kind} truncated cold"
            );
            assert_eq!(
                count_matches_cached(&source, &cache_root, "final-eof-token", None),
                Ok(0),
                "{kind} truncated cached"
            );
        }
    }

    #[test]
    fn appended_search_cache_reuses_the_stable_prefix_and_turn_context() {
        let directory = tempfile::tempdir().unwrap();
        let transcript = directory.path().join("rollout.jsonl");
        let user = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"initial question"}]}}"#;
        let first = r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"alpha answer"}]}}"#;
        let second = r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"beta continuation"}]}}"#;
        std::fs::write(&transcript, format!("{user}\n{first}\n")).unwrap();
        let source = Source::Codex(transcript.clone());
        let cache_root = directory.path().join("cache");
        assert_eq!(
            count_matches_cached(&source, &cache_root, "alpha", None),
            Ok(1)
        );

        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        writeln!(file, "{second}").unwrap();
        drop(file);

        let fingerprint = FileFingerprint::at(&transcript).unwrap();
        let cache = cache_root
            .join("history-search-events")
            .join(search_cache_key("codex", &transcript));
        let needle = b"\n\nbeta";
        assert_eq!(
            count_and_update_search_cache(&source, &transcript, &cache, fingerprint, needle),
            Some(Ok(1))
        );
        let expected = load_complete(&source, true).unwrap();
        for query in ["\n\nbeta", "initial question", "absent-token"] {
            let expected_count = expected
                .iter()
                .filter(|event| event_matches_search(event, query))
                .count();
            assert_eq!(
                count_matches_cached(&source, &cache_root, query, None),
                Ok(expected_count),
                "query={query:?}"
            );
        }
    }

    #[test]
    fn appended_newline_can_complete_an_unterminated_cached_record() {
        let directory = tempfile::tempdir().unwrap();
        let transcript = directory.path().join("rollout.jsonl");
        let user = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"initial question"}]}}"#;
        let first = r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"alpha answer"}]}}"#;
        let second = r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"beta continuation"}]}}"#;
        std::fs::write(&transcript, format!("{user}\n{first}")).unwrap();
        let source = Source::Codex(transcript.clone());
        let cache_root = directory.path().join("cache");
        assert_eq!(
            count_matches_cached(&source, &cache_root, "alpha", None),
            Ok(1)
        );

        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        writeln!(file).unwrap();
        writeln!(file, "{second}").unwrap();
        drop(file);

        let fingerprint = FileFingerprint::at(&transcript).unwrap();
        let cache = cache_root
            .join("history-search-events")
            .join(search_cache_key("codex", &transcript));
        assert_eq!(
            count_and_update_search_cache(&source, &transcript, &cache, fingerprint, b"beta"),
            Some(Ok(1))
        );
        for (query, expected) in [("alpha", 1), ("\n\nbeta", 1), ("beta", 1)] {
            assert_eq!(
                count_matches_cached(&source, &cache_root, query, None),
                Ok(expected),
                "query={query:?}"
            );
        }
    }

    #[test]
    fn appended_search_cache_does_not_reuse_stale_neighbor_query_counts() {
        let directory = tempfile::tempdir().unwrap();
        let transcript = directory.path().join("rollout.jsonl");
        let record = |text: &str| {
            format!(
                "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"{text}\"}}]}}}}"
            )
        };
        std::fs::write(&transcript, format!("{}\n", record("alpha first"))).unwrap();
        let source = Source::Codex(transcript.clone());
        let cache_root = directory.path().join("cache");
        assert_eq!(
            count_matches_cached(&source, &cache_root, "alpha", None),
            Ok(1)
        );
        let cache = cache_root
            .join("history-search-events")
            .join(search_cache_key("codex", &transcript));

        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        writeln!(file, "{}", record("alpha second")).unwrap();
        drop(file);
        let fingerprint = FileFingerprint::at(&transcript).unwrap();
        assert_eq!(
            count_and_update_search_cache(&source, &transcript, &cache, fingerprint, b"alpha"),
            Some(Ok(2))
        );

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        writeln!(file, "{}", record("alpha third")).unwrap();
        drop(file);
        let fingerprint = FileFingerprint::at(&transcript).unwrap();
        assert_eq!(
            count_and_update_search_cache(&source, &transcript, &cache, fingerprint, b"beta"),
            Some(Ok(0))
        );
        assert_eq!(
            count_matches_cached(&source, &cache_root, "alpha", None),
            Ok(3)
        );
    }

    #[test]
    fn journal_defers_valid_unterminated_final_record_until_newline() {
        let directory = tempfile::tempdir().unwrap();
        let transcript = directory.path().join("chat.jsonl");
        let first = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"first-turn"}]}}"#;
        let second = r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"unterminated-final-match"}]}}"#;
        std::fs::write(&transcript, format!("{first}\n{second}")).unwrap();
        let source = Source::Codex(transcript.clone());
        let cache_root = directory.path().join("cache");
        let journal_dir = cache_root.join("history-events");

        let before = load_cached_page(&source, &journal_dir, true, None).unwrap();
        assert!(
            !before
                .events
                .iter()
                .any(|event| event_matches_search(event, "unterminated-final-match"))
        );
        assert!(before.events.len() < load_complete(&source, true).unwrap().len());
        assert_eq!(
            count_matches_cached(&source, &cache_root, "unterminated-final-match", None),
            Ok(1)
        );
        assert_eq!(
            count_matches_cached(&source, &cache_root, "unterminated-final-match", None),
            Ok(1)
        );

        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        file.write_all(b"\n").unwrap();
        drop(file);

        let after = load_cached_page(&source, &journal_dir, true, None).unwrap();
        assert_eq!(after.events, load_complete(&source, true).unwrap());
    }
}

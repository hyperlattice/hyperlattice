//! The daemon's durable state: the event log, file contents, and what was last observed.
//!
//! A change event and the file state it leads to commit together. After a crash the watcher
//! therefore resumes from exactly the state its last event described: it cannot report the
//! same change twice or skip one.

use crate::diff::{Content, Data};
use crate::policy::DenyList;
use chrono::{DateTime, Utc};
use hl_core::{
    Author, Event, EventBody, FileChange, LoopOp, MachineId, Opaque, SessionId, Thread, Worktree,
    WorktreeId,
};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension as _, Transaction, params, types::Value as Sql,
};
use std::collections::HashMap;
use std::path::Path;

const SCHEMA: i64 = 1;
const COMPRESSION: i32 = 3;
const UNUSED_BLOBS: &str = "DELETE FROM blobs WHERE hash NOT IN (
    SELECT before FROM events WHERE before IS NOT NULL
    UNION SELECT after FROM events WHERE after IS NOT NULL
    UNION SELECT hash FROM files WHERE hash IS NOT NULL)";

pub struct Store {
    connection: Connection,
    limit: u64,
}

/// What the watcher learned about one file.
#[derive(Clone, Debug)]
pub struct Observed {
    pub path: String,
    /// `Some` while the file differs from `HEAD`. The inner value is `None` if it is deleted.
    pub state: Option<Option<Content>>,
    pub change: Option<(DateTime<Utc>, FileChange)>,
    /// The contents on both sides of the change, kept so that history can be replayed.
    pub contents: Vec<Content>,
}

#[derive(Clone, Debug, Default)]
pub struct ChangeFilter {
    /// Any of these, or all worktrees when empty.
    pub worktrees: Vec<WorktreeId>,
    pub path: Option<String>,
    pub thread: Option<SessionId>,
    pub after: u64,
    pub until: Option<u64>,
    /// Newest first when set, oldest first otherwise.
    pub newest: bool,
    pub limit: usize,
}

/// Indexed fields of a change, including the latest attribution. Readers that don't
/// display hunks can skip decompressing and parsing the event body.
pub(crate) struct ChangeInfo {
    pub seq: u64,
    pub at: DateTime<Utc>,
    pub worktree: WorktreeId,
    pub path: String,
    pub before: Option<String>,
    pub after: Option<String>,
    pub author: Author,
}

const CHANGE_COLUMNS: &str = "seq, at, worktree, path, before, after, author";

fn read_change(row: &rusqlite::Row<'_>) -> Result<ChangeInfo> {
    Ok(ChangeInfo {
        seq: row.get::<_, i64>(0)? as u64,
        at: DateTime::from_timestamp_millis(row.get(1)?).unwrap_or_default(),
        worktree: row.get_ref(2)?.as_str()?.parse().map_err(invalid)?,
        path: row.get(3)?,
        before: row.get(4)?,
        after: row.get(5)?,
        author: serde_json::from_str(row.get_ref(6)?.as_str()?).map_err(invalid)?,
    })
}

type Result<T> = rusqlite::Result<T>;

impl Store {
    pub fn open(path: &Path, limit_bytes: u64) -> Result<Self> {
        Self::initialize(path, limit_bytes, MachineId::random())
    }

    pub fn open_with_machine(path: &Path, limit_bytes: u64, machine: MachineId) -> Result<Self> {
        let mut store = Self::initialize(path, limit_bytes, machine)?;
        let old = store.machine_id()?;
        // Pre-pairing releases generated a v4 ID. Never reassign a keyed identity
        // or change the authorship of an operation already sent to peers.
        if old != machine {
            let replicated: bool =
                store
                    .connection
                    .query_row("SELECT EXISTS(SELECT 1 FROM loop_ops)", [], |r| r.get(0))?;
            if replicated || old.0.get_version_num() != 4 {
                return Err(invalid(std::io::Error::other(
                    "Restore the original machine key for this event log",
                )));
            }
            let tx = store.connection.transaction()?;
            let id = machine.to_string();
            tx.execute(
                "UPDATE threads SET body=json_set(body, '$.machine', ?1)",
                [&id],
            )?;
            tx.execute(
                "UPDATE worktrees SET body=json_set(body, '$.machine', ?1)",
                [&id],
            )?;
            {
                let mut select = tx.prepare(
                    "SELECT seq,body FROM events WHERE type IN ('thread','worktree') ORDER BY seq",
                )?;
                let mut update = tx.prepare("UPDATE events SET body=?1 WHERE seq=?2")?;
                let mut rows = select.query([])?;
                while let Some(row) = rows.next()? {
                    let bytes: Vec<u8> = row.get(1)?;
                    let decoded = zstd::decode_all(bytes.as_slice()).map_err(invalid)?;
                    let mut body: serde_json::Value =
                        serde_json::from_slice(&decoded).map_err(invalid)?;
                    body["machine"] = serde_json::Value::String(id.clone());
                    let encoded =
                        zstd::encode_all(json(&body)?.as_bytes(), COMPRESSION).map_err(invalid)?;
                    update.execute(params![encoded, row.get::<_, i64>(0)?])?;
                }
            }
            tx.execute("UPDATE meta SET value=?1 WHERE key='machine'", [&id])?;
            tx.commit()?;
        }
        Ok(store)
    }

    fn initialize(path: &Path, limit_bytes: u64, machine: MachineId) -> Result<Self> {
        let connection = Connection::open(path)?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        // Sequence numbers must survive a power cut: a peer that saw one would otherwise
        // skip the different event that reuses it.
        connection.pragma_update(None, "synchronous", "FULL")?;
        connection.execute_batch(
            "PRAGMA secure_delete = ON;
             CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS events (
                 seq INTEGER PRIMARY KEY AUTOINCREMENT,
                 at INTEGER NOT NULL,
                 type TEXT NOT NULL,
                 worktree TEXT,
                 path TEXT,
                 before TEXT,
                 after TEXT,
                 thread TEXT,
                 author TEXT,
                 body BLOB NOT NULL
             );
             CREATE INDEX IF NOT EXISTS events_by_file ON events (worktree, path, seq);
             CREATE INDEX IF NOT EXISTS events_by_thread ON events (thread, seq);
             CREATE INDEX IF NOT EXISTS events_by_tree ON events (worktree, seq)
                 WHERE type = 'change';
             CREATE TABLE IF NOT EXISTS blobs (
                 hash TEXT PRIMARY KEY, opaque TEXT, data BLOB NOT NULL
             );
             CREATE TABLE IF NOT EXISTS files (
                 worktree TEXT NOT NULL, path TEXT NOT NULL, hash TEXT,
                 PRIMARY KEY (worktree, path)
             );
             CREATE TABLE IF NOT EXISTS worktrees (
                 id TEXT PRIMARY KEY, body TEXT NOT NULL, observed INTEGER NOT NULL DEFAULT 1
             );
             CREATE TABLE IF NOT EXISTS threads (
                 id TEXT PRIMARY KEY, start INTEGER NOT NULL, body TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS threads_by_native_id
                 ON threads (json_extract(body, '$.native_id'));
             -- Restart only needs the rowids of non-idle threads.
             CREATE INDEX IF NOT EXISTS threads_active ON threads ((1))
                 WHERE json_extract(body, '$.state') IS NOT 'idle';
             CREATE TABLE IF NOT EXISTS loop_ops (
                 request TEXT PRIMARY KEY, at INTEGER NOT NULL, body TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS logs (path TEXT PRIMARY KEY, position INTEGER NOT NULL);",
        )?;
        let store = Self {
            connection,
            limit: limit_bytes,
        };
        for (key, value) in [
            ("schema", SCHEMA.to_string()),
            ("machine", machine.to_string()),
            ("log", uuid::Uuid::new_v4().to_string()),
            ("pruned", "0".into()),
        ] {
            store.connection.execute(
                "INSERT OR IGNORE INTO meta (key, value) VALUES (?1, ?2)",
                [key, &value],
            )?;
        }
        Ok(store)
    }

    /// Opens the log for queries only. Another connection may be writing to it.
    pub fn reader(path: &Path) -> Result<Self> {
        let connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(Self {
            connection,
            limit: u64::MAX,
        })
    }

    fn meta(&self, key: &str) -> Result<String> {
        self.connection
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
                row.get(0)
            })
    }

    /// Read the log ID and its last issued sequence in one snapshot, even after pruning.
    pub(crate) fn cursor(&self) -> Result<(String, u64)> {
        self.connection
            .prepare_cached(
                "SELECT meta.value, CASE WHEN s.name IS NULL THEN 0 ELSE s.seq END
                 FROM meta LEFT JOIN sqlite_sequence AS s ON s.name = 'events'
                 WHERE meta.key = 'log'",
            )?
            .query_row([], |row| Ok((row.get(0)?, row.get::<_, i64>(1)? as u64)))
    }

    pub fn machine_id(&self) -> Result<MachineId> {
        self.meta("machine")?.parse().map_err(invalid)
    }

    pub(crate) fn total_changes(&self) -> u64 {
        self.connection.total_changes()
    }

    /// Changes when the log is deleted, so a reader knows its sequence number means nothing.
    pub fn log_id(&self) -> Result<String> {
        self.meta("log")
    }

    pub fn latest(&self) -> Result<u64> {
        latest(&self.connection)
    }

    /// The last event dropped to save space. A reader that had not seen it has a gap.
    pub fn pruned(&self) -> Result<u64> {
        self.meta("pruned")?.parse().map_err(invalid)
    }

    /// Commits everything one look at a worktree found.
    pub fn observe(
        &mut self,
        worktree: WorktreeId,
        moved: Option<&Worktree>,
        files: &[Observed],
    ) -> Result<Vec<Event>> {
        if moved.is_none() && files.is_empty() {
            return Ok(Vec::new());
        }
        let transaction = self.connection.transaction()?;
        let tree = worktree.to_string();
        let mut events = Vec::new();
        if let Some(moved) = moved {
            transaction.execute(
                "INSERT INTO worktrees (id, body) VALUES (?1, ?2)
                 ON CONFLICT (id) DO UPDATE SET body = excluded.body, observed = 1",
                params![moved.id.to_string(), json(moved)?],
            )?;
            events.push(insert(
                &transaction,
                Utc::now(),
                EventBody::Worktree(moved.clone()),
            )?);
        }
        for file in files {
            if let Some((at, change)) = &file.change {
                for content in &file.contents {
                    insert_blob(&transaction, content)?;
                }
                events.push(insert(
                    &transaction,
                    *at,
                    EventBody::Change(change.clone()),
                )?);
            }
            match &file.state {
                Some(content) => {
                    if let Some(content) = content
                        && !(file.change.is_some()
                            && file.contents.iter().any(|c| c.hash == content.hash))
                    {
                        insert_blob(&transaction, content)?;
                    }
                    transaction
                        .prepare_cached(
                            "INSERT INTO files (worktree, path, hash) VALUES (?1, ?2, ?3)
                         ON CONFLICT (worktree, path) DO UPDATE SET hash = excluded.hash",
                        )?
                        .execute(params![
                            tree,
                            file.path,
                            content.as_ref().map(|content| &content.hash)
                        ])?;
                }
                None => {
                    transaction
                        .prepare_cached("DELETE FROM files WHERE worktree = ?1 AND path = ?2")?
                        .execute(params![tree, file.path])?;
                }
            }
        }
        transaction.commit()?;
        Ok(events)
    }

    /// Records a thread, and logs it if anything a reader sees has changed.
    pub fn save_thread(&mut self, thread: &Thread) -> Result<Option<Event>> {
        self.save_progress(thread, &[])
    }

    /// Records a thread together with how far its logs were read. Each commit waits for the
    /// disk, so they share one.
    pub fn save_progress(
        &mut self,
        thread: &Thread,
        logs: &[(String, u64)],
    ) -> Result<Option<Event>> {
        let transaction = self.connection.transaction()?;
        for (log, position) in logs {
            transaction.execute(
                "INSERT INTO logs (path, position) VALUES (?1, ?2)
                 ON CONFLICT (path) DO UPDATE SET position = excluded.position",
                params![log, *position as i64],
            )?;
        }
        let event = write_thread(&transaction, thread, None)?;
        transaction.commit()?;
        Ok(event)
    }

    /// Discovery and restart can change many threads at once. Share one durable commit,
    /// keeping the same event order and starting cursors as individual saves.
    pub(crate) fn save_threads(&mut self, threads: &[Thread]) -> Result<()> {
        if threads.is_empty() {
            return Ok(());
        }
        let mut start = None;
        let transaction = self.connection.transaction()?;
        for thread in threads {
            if let Some(event) = write_thread(&transaction, thread, start)? {
                start = Some(event.seq);
            }
        }
        transaction.commit()
    }

    pub fn attribute(&mut self, change: u64, author: Author) -> Result<Event> {
        let transaction = self.connection.transaction()?;
        let event = write_attribution(&transaction, change, author)?;
        transaction.commit()?;
        Ok(event)
    }

    pub(crate) fn attribute_batch(
        &mut self,
        updates: impl IntoIterator<Item = (u64, Author)>,
    ) -> Result<()> {
        let transaction = self.connection.transaction()?;
        for (change, author) in updates {
            write_attribution(&transaction, change, author)?;
        }
        transaction.commit()
    }

    /// Logs events that did not come from watching files. An operation whose request was
    /// already recorded is skipped, so a retry changes nothing.
    pub fn record(&mut self, bodies: Vec<EventBody>) -> Result<Vec<Event>> {
        let transaction = self.connection.transaction()?;
        let mut events = Vec::new();
        for body in bodies {
            if let EventBody::Loop { op } = &body
                && !insert_op(&transaction, op)?
            {
                continue;
            }
            events.push(insert(&transaction, Utc::now(), body)?);
        }
        transaction.commit()?;
        Ok(events)
    }

    /// Stores operations made on other machines. Returns the ones that were new.
    pub fn import_ops(&mut self, ops: Vec<LoopOp>) -> Result<Vec<LoopOp>> {
        let transaction = self.connection.transaction()?;
        let mut new = Vec::new();
        for op in ops {
            if insert_op(&transaction, &op)? {
                new.push(op);
            }
        }
        transaction.commit()?;
        Ok(new)
    }

    /// Every loop operation, in the order all machines agree on.
    pub fn loop_ops(&self) -> Result<Vec<LoopOp>> {
        self.documents("SELECT body FROM loop_ops ORDER BY at, request")
    }

    /// Drops the last observed file states, so that the next look at each worktree starts
    /// over instead of reporting what happened in between.
    pub fn forget_states(&mut self) -> Result<()> {
        self.connection
            .execute_batch("BEGIN; DELETE FROM files; UPDATE worktrees SET observed = 0; COMMIT;")
    }

    /// The worktree as last observed, unless its state was forgotten.
    pub fn observed(&self, id: WorktreeId) -> Result<Option<Worktree>> {
        self.connection
            .query_row(
                "SELECT body FROM worktrees WHERE id = ?1 AND observed",
                [id.to_string()],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|text| serde_json::from_str(&text).map_err(invalid))
            .transpose()
    }

    /// Deletes everything recorded about denied files.
    pub fn purge(&mut self, deny: &DenyList) -> Result<()> {
        let transaction = self.connection.transaction()?;
        for table in ["events", "files"] {
            let paths: Vec<String> = transaction
                .prepare(&format!(
                    "SELECT DISTINCT path FROM {table} WHERE path IS NOT NULL"
                ))?
                .query_map([], |row| row.get(0))?
                .collect::<Result<_>>()?;
            for path in paths.iter().filter(|path| deny.denies(path)) {
                transaction.execute(&format!("DELETE FROM {table} WHERE path = ?1"), [path])?;
            }
        }
        transaction.execute(UNUSED_BLOBS, [])?;
        transaction.commit()?;
        // The write-ahead log still holds the old pages until it is folded in.
        self.connection
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
    }

    pub fn thread(&self, id: SessionId) -> Result<Option<Thread>> {
        read_thread(&self.connection, &id.to_string())
    }

    pub(crate) fn thread_with_start(&self, id: SessionId) -> Result<Option<(Thread, u64)>> {
        self.connection
            .prepare_cached("SELECT body, start FROM threads WHERE id = ?1")?
            .query_row([id.to_string()], |row| {
                let thread = serde_json::from_str(row.get_ref(0)?.as_str()?).map_err(invalid)?;
                Ok((thread, row.get::<_, i64>(1)? as u64))
            })
            .optional()
    }

    /// An agent may identify itself by its provider's session ID or our thread ID.
    /// The same native ID can appear in more than one account.
    pub(crate) fn thread_candidates(&self, native: &str) -> Result<Vec<Thread>> {
        self.connection
            .prepare_cached(
                "SELECT body FROM threads
                 WHERE json_extract(body, '$.native_id') = ?1 OR id = ?1 ORDER BY rowid",
            )?
            .query_map([native], |row| {
                serde_json::from_str(row.get_ref(0)?.as_str()?).map_err(invalid)
            })?
            .collect()
    }

    pub(crate) fn active_threads(&self) -> Result<Vec<Thread>> {
        // Restart emits events in rowid order. Unary + keeps SQLite from choosing
        // a full table scan to satisfy the ordering instead of sorting the matches.
        self.documents(
            "SELECT body FROM threads WHERE json_extract(body, '$.state') IS NOT 'idle'
             ORDER BY +rowid",
        )
    }

    pub fn threads(&self) -> Result<Vec<Thread>> {
        self.documents("SELECT body FROM threads")
    }

    pub fn worktrees(&self) -> Result<Vec<Worktree>> {
        self.documents("SELECT body FROM worktrees")
    }

    pub(crate) fn worktree(&self, id: WorktreeId) -> Result<Option<Worktree>> {
        self.connection
            .prepare_cached("SELECT body FROM worktrees WHERE id = ?1")?
            .query_row([id.to_string()], |row| {
                serde_json::from_str(row.get_ref(0)?.as_str()?).map_err(invalid)
            })
            .optional()
    }

    fn documents<T: serde::de::DeserializeOwned>(&self, sql: &str) -> Result<Vec<T>> {
        let mut statement = self.connection.prepare_cached(sql)?;
        statement
            .query_map([], |row| {
                serde_json::from_str(row.get_ref(0)?.as_str()?).map_err(invalid)
            })?
            .collect()
    }

    /// The log position when a thread was first seen. Changes after it make up the thread's
    /// diff against its starting snapshot.
    pub fn thread_start(&self, thread: SessionId) -> Result<Option<u64>> {
        self.connection
            .query_row(
                "SELECT start FROM threads WHERE id = ?1",
                [thread.to_string()],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map(|start| start.map(|start| start as u64))
    }

    pub fn log_position(&self, log: &str) -> Result<Option<u64>> {
        self.connection
            .query_row("SELECT position FROM logs WHERE path = ?1", [log], |row| {
                row.get::<_, i64>(0)
            })
            .optional()
            .map(|position| position.map(|position| position as u64))
    }

    /// The files that differed from `HEAD` when the worktree was last observed.
    pub fn tracked(&self, worktree: WorktreeId) -> Result<HashMap<String, Option<Content>>> {
        self.tracked_where(worktree, |_| true)
    }

    /// Only inflate file contents that will actually be compared.
    pub(crate) fn tracked_where(
        &self,
        worktree: WorktreeId,
        include: impl Fn(&str) -> bool,
    ) -> Result<HashMap<String, Option<Content>>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT b.opaque, b.data, f.path, b.hash FROM files AS f
                LEFT JOIN blobs AS b ON b.hash = f.hash WHERE f.worktree = ?1",
        )?;
        let mut rows = statement.query([worktree.to_string()])?;
        let mut files = HashMap::new();
        while let Some(row) = rows.next()? {
            let path = row.get_ref(2)?.as_str()?;
            if include(path) {
                let content = row
                    .get::<_, Option<String>>(3)?
                    .map(|hash| read_content(row, hash))
                    .transpose()?;
                files.insert(path.to_owned(), content);
            }
        }
        Ok(files)
    }

    pub fn content(&self, hash: &str) -> Result<Option<Content>> {
        self.connection
            .prepare_cached("SELECT opaque, data FROM blobs WHERE hash = ?1")?
            .query_row([hash], |row| read_content(row, hash.to_owned()))
            .optional()
    }

    /// Events in the order they were logged, or `None` if some after `seq` were pruned.
    pub fn read_on(&self, seq: u64, limit: usize) -> Result<Option<Vec<Event>>> {
        let events = self.events_after(seq, limit)?;
        // Checked second, so that pruning between the two reads is noticed.
        Ok((seq >= self.pruned()?).then_some(events))
    }

    /// Events in the order they were logged, saying what was known then.
    pub fn events_after(&self, seq: u64, limit: usize) -> Result<Vec<Event>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT seq, at, body, NULL FROM events WHERE seq > ?1 ORDER BY seq LIMIT ?2",
        )?;
        let rows = statement.query_map(params![seq as i64, limit as i64], read_event)?;
        rows.collect()
    }

    /// File changes with the best attribution known now.
    pub fn changes(&self, filter: &ChangeFilter) -> Result<Vec<Event>> {
        self.select_changes(filter, "seq, at, body, author", read_event)
    }

    pub(crate) fn change_info(&self, filter: &ChangeFilter) -> Result<Vec<ChangeInfo>> {
        self.select_changes(filter, CHANGE_COLUMNS, read_change)
    }

    pub(crate) fn change_at(&self, seq: u64) -> Result<Option<ChangeInfo>> {
        self.connection
            .prepare_cached(&format!(
                "SELECT {CHANGE_COLUMNS} FROM events WHERE seq = ?1 AND type = 'change'"
            ))?
            .query_row([seq as i64], read_change)
            .optional()
    }

    /// Stream the latest edits through the target, oldest first. Sort only sequence
    /// numbers so large event bodies need not be held in memory together.
    pub(crate) fn replay(
        &self,
        target: &ChangeInfo,
        limit: usize,
        mut visit: impl FnMut(FileChange) -> Result<()>,
    ) -> Result<()> {
        let mut statement = self.connection.prepare_cached(
            "SELECT seq, at, body, author FROM events WHERE seq IN (
                 SELECT seq FROM events WHERE type = 'change' AND worktree = ?1
                     AND path = ?2 AND seq <= ?3 ORDER BY seq DESC LIMIT ?4
             ) ORDER BY seq",
        )?;
        let rows = statement.query_map(
            params![
                target.worktree.to_string(),
                target.path,
                target.seq as i64,
                limit as i64
            ],
            read_event,
        )?;
        for event in rows {
            if let EventBody::Change(change) = event?.body {
                visit(change)?;
            }
        }
        Ok(())
    }

    fn select_changes<T>(
        &self,
        filter: &ChangeFilter,
        columns: &str,
        read: impl FnMut(&rusqlite::Row<'_>) -> Result<T>,
    ) -> Result<Vec<T>> {
        let mut sql = format!("SELECT {columns} FROM events WHERE type = 'change' AND seq > ?");
        let mut values = vec![Sql::Integer(filter.after as i64)];
        if let Some(until) = filter.until {
            sql.push_str(" AND seq <= ?");
            values.push(Sql::Integer(until as i64));
        }
        if !filter.worktrees.is_empty() {
            let slots = vec!["?"; filter.worktrees.len()].join(", ");
            sql.push_str(&format!(" AND worktree IN ({slots})"));
            values.extend(filter.worktrees.iter().map(|id| Sql::Text(id.to_string())));
        }
        for (column, value) in [
            ("path", filter.path.clone()),
            ("thread", filter.thread.map(|id| id.to_string())),
        ] {
            if let Some(value) = value {
                sql.push_str(&format!(" AND {column} = ?"));
                values.push(Sql::Text(value));
            }
        }
        sql.push_str(if filter.newest {
            " ORDER BY seq DESC LIMIT ?"
        } else {
            " ORDER BY seq LIMIT ?"
        });
        values.push(Sql::Integer(filter.limit.max(1) as i64));
        let mut statement = self.connection.prepare_cached(&sql)?;
        let rows = statement.query_map(rusqlite::params_from_iter(values), read)?;
        rows.collect()
    }

    // SQLite takes before from the row with the minimum seq for each path.
    const FIRST_CHANGES: &str = "SELECT path, before, MIN(seq) FROM events
        WHERE type = 'change' AND worktree = ?1 AND seq > ?2 GROUP BY path";

    /// For each file changed after `seq`, the hash of its content before the first change.
    pub fn first_changes(
        &self,
        worktree: WorktreeId,
        seq: u64,
    ) -> Result<HashMap<String, Option<String>>> {
        let mut statement = self.connection.prepare_cached(Self::FIRST_CHANGES)?;
        let rows = statement.query_map(params![worktree.to_string(), seq as i64], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        rows.collect()
    }

    pub(crate) fn first_change_contents(
        &self,
        worktree: WorktreeId,
        seq: u64,
    ) -> Result<HashMap<String, Option<Content>>> {
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT b.opaque, b.data, f.path, b.hash FROM ({}) AS f
             LEFT JOIN blobs AS b ON b.hash = f.before",
            Self::FIRST_CHANGES
        ))?;
        let rows = statement.query_map(params![worktree.to_string(), seq as i64], |row| {
            let content = row
                .get::<_, Option<String>>(3)?
                .map(|hash| read_content(row, hash))
                .transpose()?;
            Ok((row.get(2)?, content))
        })?;
        rows.collect()
    }

    /// Changes since `since` whose author is not certain.
    pub(crate) fn unsettled(&self, since: DateTime<Utc>) -> Result<Vec<ChangeInfo>> {
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT {CHANGE_COLUMNS} FROM events
             WHERE type = 'change' AND at >= ?1 AND author NOT LIKE '%\"certain\"%'
             ORDER BY seq",
        ))?;
        let rows = statement.query_map([since.timestamp_millis()], read_change)?;
        rows.collect()
    }

    fn used_bytes(&self) -> Result<u64> {
        let pragma = |name| {
            self.connection
                .pragma_query_value(None, name, |row| row.get::<_, i64>(0))
        };
        Ok(((pragma("page_count")? - pragma("freelist_count")?) * pragma("page_size")?) as u64)
    }

    /// Drops the oldest events, and contents nothing refers to, once the log is over its
    /// limit. Returns how many events were dropped.
    pub fn prune(&mut self) -> Result<usize> {
        let mut dropped = 0;
        while self.used_bytes()? > self.limit {
            let transaction = self.connection.transaction()?;
            let last: Option<i64> = transaction.query_row(
                "SELECT MAX(seq) FROM (SELECT seq FROM events ORDER BY seq
                     LIMIT (SELECT MAX(COUNT(*) / 5, 1) FROM events))",
                [],
                |row| row.get(0),
            )?;
            let removed = transaction.execute("DELETE FROM events WHERE seq <= ?1", [last])?;
            if let Some(last) = last {
                transaction.execute(
                    "INSERT OR REPLACE INTO meta (key, value) VALUES ('pruned', ?1)",
                    [last.to_string()],
                )?;
            }
            transaction.execute(UNUSED_BLOBS, [])?;
            transaction.commit()?;
            dropped += removed;
            if removed == 0 {
                break;
            }
        }
        Ok(dropped)
    }
}

fn invalid(error: impl std::error::Error + Send + Sync + 'static) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error))
}

fn json(value: &impl serde::Serialize) -> Result<String> {
    serde_json::to_string(value)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
}

fn latest(connection: &Connection) -> Result<u64> {
    // The counter outlives pruned rows.
    connection
        .query_row(
            "SELECT seq FROM sqlite_sequence WHERE name = 'events'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .map(|seq| seq.unwrap_or(0) as u64)
}

fn read_thread(connection: &Connection, id: &str) -> Result<Option<Thread>> {
    connection
        .prepare_cached("SELECT body FROM threads WHERE id = ?1")?
        .query_row([id], |row| {
            serde_json::from_str(row.get_ref(0)?.as_str()?).map_err(invalid)
        })
        .optional()
}

fn write_thread(
    transaction: &Transaction<'_>,
    thread: &Thread,
    start: Option<u64>,
) -> Result<Option<Event>> {
    let id = thread.id.to_string();
    if let Some(mut old) = read_thread(transaction, &id)? {
        if old == *thread {
            return Ok(None);
        }
        transaction
            .prepare_cached("UPDATE threads SET body = ?2 WHERE id = ?1")?
            .execute(params![id, json(thread)?])?;
        // Activity timestamps move with every log line and do not warrant an event.
        old.updated_at = thread.updated_at;
        if old == *thread {
            return Ok(None);
        }
    } else {
        let start = match start {
            Some(seq) => seq,
            None => latest(transaction)?,
        };
        transaction
            .prepare_cached("INSERT INTO threads (id, start, body) VALUES (?1, ?2, ?3)")?
            .execute(params![id, start as i64, json(thread)?])?;
    }
    insert(
        transaction,
        thread.updated_at,
        EventBody::Thread(thread.clone()),
    )
    .map(Some)
}

fn write_attribution(transaction: &Transaction<'_>, change: u64, author: Author) -> Result<Event> {
    transaction
        .prepare_cached("UPDATE events SET author = ?2, thread = ?3 WHERE seq = ?1")?
        .execute(params![
            change as i64,
            json(&author)?,
            author.thread().map(|thread| thread.to_string())
        ])?;
    insert(
        transaction,
        Utc::now(),
        EventBody::Attribution { change, author },
    )
}

fn insert(transaction: &Transaction<'_>, at: DateTime<Utc>, body: EventBody) -> Result<Event> {
    let (kind, change) = match &body {
        EventBody::Thread(_) => ("thread", None),
        EventBody::Worktree(_) => ("worktree", None),
        EventBody::Change(change) => ("change", Some(change)),
        EventBody::Attribution { .. } => ("attribution", None),
        EventBody::Loop { .. } => ("loop", None),
    };
    let data = zstd::encode_all(json(&body)?.as_bytes(), COMPRESSION)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    transaction
        .prepare_cached(
            "INSERT INTO events (at, type, worktree, path, before, after, thread, author, body)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?
        .execute(params![
            at.timestamp_millis(),
            kind,
            change.map(|change| change.worktree.to_string()),
            change.map(|change| &change.path),
            change.and_then(|change| change.before.as_ref()),
            change.and_then(|change| change.after.as_ref()),
            change
                .and_then(|change| change.author.thread())
                .map(|thread| thread.to_string()),
            change.map(|change| json(&change.author)).transpose()?,
            data,
        ])?;
    Ok(Event {
        seq: transaction.last_insert_rowid() as u64,
        at: DateTime::from_timestamp_millis(at.timestamp_millis()).unwrap_or(at),
        body,
    })
}

/// Kept apart from events, which are pruned. Returns whether the operation is new.
fn insert_op(transaction: &Transaction<'_>, op: &LoopOp) -> Result<bool> {
    // Slot updates supersede older snapshots. Keep history in the bounded event log only.
    if let Some(slot) = hl_loop::slot(op) {
        let key = format!("slot:{slot}");
        let previous = transaction
            .prepare_cached("SELECT body FROM loop_ops WHERE request=?1")?
            .query_row([&key], |row| row.get::<_, String>(0))
            .optional()?;
        if let Some(body) = previous {
            let known: LoopOp = serde_json::from_str(&body).map_err(invalid)?;
            if known.request == op.request || hl_loop::order(&known) >= hl_loop::order(op) {
                return Ok(false);
            }
        }
        transaction
            .prepare_cached(
                "INSERT OR REPLACE INTO loop_ops (request, at, body) VALUES (?1, ?2, ?3)",
            )?
            .execute(params![key, op.at.timestamp_millis(), json(op)?])?;
        return Ok(true);
    }
    let added = transaction
        .prepare_cached("INSERT OR IGNORE INTO loop_ops (request, at, body) VALUES (?1, ?2, ?3)")?
        .execute(params![
            format!("{}:{}", op.machine, op.request),
            op.at.timestamp_millis(),
            json(op)?
        ])?;
    Ok(added > 0)
}

fn insert_blob(transaction: &Transaction<'_>, content: &Content) -> Result<()> {
    let exists = transaction
        .prepare_cached("SELECT 1 FROM blobs WHERE hash = ?1")?
        .exists([&content.hash])?;
    if exists {
        return Ok(());
    }
    let (opaque, data) = match &content.data {
        Data::Text(text) => (
            None,
            zstd::encode_all(text.as_bytes(), COMPRESSION)
                .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?,
        ),
        Data::Opaque(Opaque::Binary) => (Some("binary"), Vec::new()),
        Data::Opaque(Opaque::TooLarge) => (Some("too_large"), Vec::new()),
    };
    transaction
        .prepare_cached("INSERT INTO blobs (hash, opaque, data) VALUES (?1, ?2, ?3)")?
        .execute(params![content.hash, opaque, data])
        .map(drop)
}

fn read_content(row: &rusqlite::Row<'_>, hash: String) -> Result<Content> {
    let data = match row.get::<_, Option<String>>(0)?.as_deref() {
        Some("too_large") => Data::Opaque(Opaque::TooLarge),
        Some(_) => Data::Opaque(Opaque::Binary),
        None => {
            let text = zstd::decode_all(row.get_ref(1)?.as_blob()?).map_err(invalid)?;
            Data::Text(String::from_utf8(text).map_err(invalid)?.into())
        }
    };
    Ok(Content { hash, data })
}

fn read_event(row: &rusqlite::Row<'_>) -> Result<Event> {
    let text = zstd::decode_all(row.get_ref(2)?.as_blob()?).map_err(invalid)?;
    let mut body: EventBody = serde_json::from_slice(&text).map_err(invalid)?;
    if let EventBody::Change(change) = &mut body
        && let Some(author) = row.get::<_, Option<String>>(3)?
    {
        change.author = serde_json::from_str(&author).map_err(invalid)?;
    }
    Ok(Event {
        seq: row.get::<_, i64>(0)? as u64,
        at: DateTime::from_timestamp_millis(row.get(1)?).unwrap_or_default(),
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::compare;
    use hl_core::Certainty;

    const TREE: WorktreeId = WorktreeId::from_u128(1);

    fn observed(path: &str, before: Option<&str>, after: Option<&str>) -> Observed {
        let content = |text: Option<&str>| text.map(|text| Content::new(text.as_bytes()));
        let (before, after) = (content(before), content(after));
        let (kind, body) = compare(before.as_ref(), after.as_ref());
        Observed {
            path: path.into(),
            state: Some(after.clone()),
            change: Some((
                Utc::now(),
                FileChange {
                    worktree: TREE,
                    path: path.into(),
                    kind,
                    body,
                    before: before.as_ref().map(|content| content.hash.clone()),
                    after: after.as_ref().map(|content| content.hash.clone()),
                    author: Author::Unknown,
                },
            )),
            contents: before.into_iter().chain(after).collect(),
        }
    }

    #[test]
    fn first_change_contents_match_hash_lookups_after_cutoff() {
        let mut store = Store::open(Path::new(":memory:"), u64::MAX).unwrap();
        let files = [
            observed("edited", None, Some("base")),
            observed("edited", Some("base"), Some("middle")),
            observed("edited", Some("middle"), Some("end")),
            observed("new", None, Some("created")),
            observed("binary", Some("binary\0"), None),
            observed("missing", Some("lost"), None),
        ];
        store.observe(TREE, None, &files).unwrap();
        let lost = Content::new(b"lost").hash;
        store
            .connection
            .execute("DELETE FROM blobs WHERE hash = ?1", [&lost])
            .unwrap();

        let hashes = store.first_changes(TREE, 1).unwrap();
        assert_eq!(hashes["missing"], Some(lost));
        let contents = store.first_change_contents(TREE, 1).unwrap();
        assert_eq!(contents["edited"], Some(Content::new(b"base")));
        assert_eq!(contents["new"], None);
        assert_eq!(contents["binary"], Some(Content::new(b"binary\0")));
        assert_eq!(contents["missing"], None);
    }

    #[test]
    fn changes_and_file_states_survive_a_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.db");
        let mut store = Store::open(&path, u64::MAX).unwrap();
        let (machine, log) = (store.machine_id().unwrap(), store.log_id().unwrap());
        let first = store
            .observe(TREE, None, &[observed("a", Some("1\n"), Some("2\n"))])
            .unwrap();
        store
            .observe(TREE, None, &[observed("b", Some("x\n"), None)])
            .unwrap();
        drop(store);

        let store = Store::open(&path, u64::MAX).unwrap();
        assert_eq!(store.machine_id().unwrap(), machine);
        assert_eq!(store.log_id().unwrap(), log);
        assert_eq!(store.latest().unwrap(), 2);
        let events = store.events_after(0, 10).unwrap();
        assert_eq!(events[0], first[0]);
        assert_eq!(store.events_after(1, 10).unwrap().len(), 1);
        let tracked = store.tracked(TREE).unwrap();
        assert_eq!(tracked["a"], Some(Content::new(b"2\n")));
        assert_eq!(tracked["b"], None);
        let EventBody::Change(change) = &events[0].body else {
            panic!("expected a change");
        };
        assert_eq!(
            store.content(change.before.as_ref().unwrap()).unwrap(),
            Some(Content::new(b"1\n"))
        );
    }

    #[test]
    fn replay_preserves_attribution_across_checkouts_and_binary_edits() {
        let mut store = Store::open(Path::new(":memory:"), u64::MAX).unwrap();
        let first = Author::Thread {
            thread: SessionId::from_u128(7),
            certainty: Certainty::Certain,
        };
        let files = [
            observed("a", Some("base\n"), Some("base\nadded\n")),
            observed("b", None, Some("elsewhere\n")),
            observed(
                "a",
                Some("checkout\nadded\n"),
                Some("checkout\nadded\nlast\n"),
            ),
            observed("a", Some("checkout\nadded\nlast\n"), Some("binary\0")),
            observed("a", Some("binary\0"), Some("text again\n")),
        ];
        store.observe(TREE, None, &files).unwrap();
        store.attribute(1, first).unwrap();
        let revision = crate::query::revision(&store, 3).unwrap();
        assert_eq!(revision.before.as_deref(), Some("checkout\nadded\n"));
        assert_eq!(revision.after.as_deref(), Some("checkout\nadded\nlast\n"));
        assert_eq!(revision.authors, [first, Author::Unknown]);
        assert_eq!(revision.lines, [None, Some(0), Some(1)]);
        assert!(crate::query::revision(&store, 4).unwrap().lines.is_empty());
        let revision = crate::query::revision(&store, 5).unwrap();
        assert_eq!(revision.lines, [Some(0)]);
        assert_eq!(revision.authors, [Author::Unknown]);
        assert!(crate::query::revision(&store, 6).is_err());

        let mut visits = Vec::new();
        let target = store.change_at(5).unwrap().unwrap();
        store
            .replay(&target, 2, |change| {
                visits.push(change.after);
                Ok(())
            })
            .unwrap();
        assert_eq!(visits, [target.before, target.after]);
    }

    #[test]
    fn metadata_queries_do_not_decode_diffs_or_unrelated_files() {
        let mut store = Store::open(Path::new(":memory:"), u64::MAX).unwrap();
        store
            .observe(
                TREE,
                None,
                &[
                    observed("a", None, Some("one")),
                    observed("b", None, Some("two")),
                    observed("c", Some("three"), None),
                ],
            )
            .unwrap();
        store
            .connection
            .execute("UPDATE events SET body = X'00'", [])
            .unwrap();
        store
            .connection
            .execute(
                "UPDATE blobs SET data = X'00' WHERE hash = ?1",
                [Content::new(b"two").hash],
            )
            .unwrap();
        let changes = store
            .change_info(&ChangeFilter {
                worktrees: vec![TREE],
                newest: true,
                until: Some(2),
                limit: 1,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(changes[0].path, "b");
        assert_eq!(store.unsettled(DateTime::UNIX_EPOCH).unwrap().len(), 3);
        let files = store.tracked_where(TREE, |p| p != "b").unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files["a"], Some(Content::new(b"one")));
        assert_eq!(files["c"], None);
    }

    #[test]
    fn a_clean_file_is_forgotten() {
        let mut store = Store::open(Path::new(":memory:"), u64::MAX).unwrap();
        store
            .observe(TREE, None, &[observed("a", None, Some("2\n"))])
            .unwrap();
        let committed = Observed {
            path: "a".into(),
            state: None,
            change: None,
            contents: Vec::new(),
        };
        assert_eq!(store.observe(TREE, None, &[committed]).unwrap(), []);
        assert!(store.tracked(TREE).unwrap().is_empty());
    }

    #[test]
    fn failed_attribution_batch_rolls_back_authors_and_events() {
        let mut store = Store::open(Path::new(":memory:"), u64::MAX).unwrap();
        let files = [
            observed("a", None, Some("1")),
            observed("b", None, Some("2")),
        ];
        store.observe(TREE, None, &files).unwrap();
        let author = Author::Thread {
            thread: SessionId::from_u128(9),
            certainty: Certainty::Certain,
        };
        store
            .connection
            .execute_batch(
                "CREATE TRIGGER reject_second BEFORE UPDATE ON events
                 WHEN OLD.seq = 2 BEGIN SELECT RAISE(ABORT, 'write failed'); END;",
            )
            .unwrap();
        assert!(store.attribute_batch([(1, author), (2, author)]).is_err());
        assert_eq!(store.latest().unwrap(), 2);
        assert_eq!(store.unsettled(DateTime::UNIX_EPOCH).unwrap().len(), 2);
    }

    #[test]
    fn later_attribution_is_logged_and_applied_to_queries() {
        let mut store = Store::open(Path::new(":memory:"), u64::MAX).unwrap();
        store
            .observe(TREE, None, &[observed("a", None, Some("1\n"))])
            .unwrap();
        let thread = SessionId::from_u128(9);
        let author = Author::Thread {
            thread,
            certainty: Certainty::Certain,
        };
        assert_eq!(store.unsettled(DateTime::UNIX_EPOCH).unwrap().len(), 1);
        assert_eq!(store.attribute(1, author).unwrap().seq, 2);
        assert_eq!(store.unsettled(DateTime::UNIX_EPOCH).unwrap().len(), 0);
        let found = store
            .changes(&ChangeFilter {
                thread: Some(thread),
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert!(
            matches!(&found[..], [Event { seq: 1, body: EventBody::Change(change), .. }]
            if change.author == author)
        );
        // The log itself is append-only: the first entry still says what was known then.
        assert!(matches!(&store.events_after(0, 1).unwrap()[0].body,
            EventBody::Change(change) if change.author == Author::Unknown));
    }

    #[test]
    fn cursor_distinguishes_an_empty_log_from_pruned_or_invalid_state() {
        let mut store = Store::open(Path::new(":memory:"), 0).unwrap();
        let log = store.log_id().unwrap();
        assert_eq!(store.cursor().unwrap(), (log.clone(), 0));
        let event = store.save_thread(&example_thread()).unwrap().unwrap();
        assert_eq!(store.cursor().unwrap(), (log.clone(), event.seq));
        assert_eq!(store.prune().unwrap(), 1);
        assert_eq!(store.cursor().unwrap(), (log, event.seq));

        store
            .connection
            .execute(
                "UPDATE sqlite_sequence SET seq = NULL WHERE name = 'events'",
                [],
            )
            .unwrap();
        assert!(store.cursor().is_err());
        store
            .connection
            .execute("DELETE FROM meta WHERE key = 'log'", [])
            .unwrap();
        assert!(matches!(
            store.cursor(),
            Err(rusqlite::Error::QueryReturnedNoRows)
        ));
    }

    #[test]
    fn pruning_keeps_sequence_numbers_and_current_file_contents() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("log.db"), 200 * 1024).unwrap();
        // Numbers from a simple generator, so that contents do not compress away.
        let mut state = 7u64;
        let mut text = || {
            (0..2000)
                .map(|_| {
                    state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                    format!("{:x}\n", state >> 33)
                })
                .collect::<String>()
        };
        let mut last = None::<String>;
        for _ in 0..40 {
            let next = text();
            store
                .observe(TREE, None, &[observed("a", last.as_deref(), Some(&next))])
                .unwrap();
            last = Some(next);
        }
        assert!(store.prune().unwrap() > 0);
        assert!(store.used_bytes().unwrap() <= 200 * 1024);
        assert_eq!(store.latest().unwrap(), 40);
        let pruned = store.pruned().unwrap();
        assert!(pruned >= 1);
        assert_eq!(store.read_on(pruned - 1, 10).unwrap(), None);
        assert_eq!(
            store.read_on(pruned, 1).unwrap().unwrap()[0].seq,
            pruned + 1
        );
        assert_eq!(
            store.tracked(TREE).unwrap()["a"],
            Some(Content::new(last.unwrap().as_bytes()))
        );
        let next = store
            .observe(TREE, None, &[observed("b", None, Some("1\n"))])
            .unwrap();
        assert_eq!(next[0].seq, 41);
    }

    #[test]
    fn purging_removes_every_trace_of_denied_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.db");
        let mut store = Store::open(&path, u64::MAX).unwrap();
        let secret = observed("internal/plan", None, Some("first launch codeword\n"));
        store
            .observe(TREE, None, &[secret, observed("a", None, Some("1\n"))])
            .unwrap();
        store
            .purge(&DenyList::new(&["internal/".to_owned()]).unwrap())
            .unwrap();
        assert_eq!(store.events_after(0, 10).unwrap().len(), 1);
        assert_eq!(store.tracked(TREE).unwrap().len(), 1);
        let blobs: i64 = store
            .connection
            .query_row("SELECT COUNT(*) FROM blobs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(blobs, 1);
        for file in std::fs::read_dir(dir.path()).unwrap() {
            let bytes = std::fs::read(file.unwrap().path()).unwrap();
            assert!(!bytes.windows(13).any(|window| window == b"internal/plan"));
        }
    }

    fn example_thread() -> Thread {
        Thread {
            machine: MachineId::from_u128(1),
            id: SessionId::from_u128(1),
            tool: hl_core::Tool::Codex,
            agent: None,
            native_id: "n".into(),
            is_subagent: false,
            title: "Fix".into(),
            state: hl_core::ThreadState::Idle,
            cwd: Some("/x".into()),
            worktrees: vec![],
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn a_new_thread_starts_after_the_last_pruned_event() {
        let mut store = Store::open(Path::new(":memory:"), 0).unwrap();
        let mut thread = example_thread();
        let first = store.save_thread(&thread).unwrap().unwrap();
        assert_eq!(store.prune().unwrap(), 1);
        thread.id = SessionId::from_u128(2);
        store.save_thread(&thread).unwrap();
        assert_eq!(store.thread_start(thread.id).unwrap(), Some(first.seq));
    }

    #[test]
    fn restart_finds_active_threads_in_insertion_order_in_existing_stores() {
        use hl_core::ThreadState;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.db");
        let mut store = Store::open(&path, u64::MAX).unwrap();
        store
            .connection
            .execute_batch("DROP INDEX threads_active")
            .unwrap();
        let idle = example_thread();
        let mut working = Thread {
            id: SessionId::from_u128(3),
            state: ThreadState::Working,
            ..idle.clone()
        };
        let blocked = Thread {
            id: SessionId::from_u128(2),
            state: ThreadState::Blocked,
            ..idle.clone()
        };
        store
            .save_threads(&[working.clone(), idle, blocked.clone()])
            .unwrap();
        drop(store);

        let mut store = Store::open(&path, u64::MAX).unwrap();
        store
            .connection
            .pragma_update(None, "reverse_unordered_selects", true)
            .unwrap();
        assert_eq!(
            store.active_threads().unwrap(),
            [working.clone(), blocked.clone()]
        );
        working.state = ThreadState::Idle;
        store.save_threads(&[working]).unwrap();
        assert_eq!(store.active_threads().unwrap(), [blocked]);
    }

    #[test]
    fn a_batch_preserves_starting_cursors_and_rolls_back_on_failure() {
        let mut store = Store::open(Path::new(":memory:"), u64::MAX).unwrap();
        let first = example_thread();
        let mut updated = first.clone();
        updated.updated_at += chrono::Duration::seconds(1);
        let second = Thread {
            id: SessionId::from_u128(2),
            state: hl_core::ThreadState::Blocked,
            ..first.clone()
        };
        let batch = [first.clone(), updated.clone(), second.clone()];
        store
            .connection
            .execute_batch(
                "CREATE TRIGGER reject_second BEFORE INSERT ON threads
             WHEN json_extract(NEW.body, '$.state') = 'blocked'
             BEGIN SELECT RAISE(ABORT, 'write failed'); END;",
            )
            .unwrap();
        assert!(store.save_threads(&batch).is_err());
        assert_eq!(store.latest().unwrap(), 0);
        assert!(store.threads().unwrap().is_empty());
        store
            .connection
            .execute_batch("DROP TRIGGER reject_second")
            .unwrap();
        store.save_threads(&batch).unwrap();
        assert_eq!(store.thread_start(first.id).unwrap(), Some(0));
        assert_eq!(store.thread_start(second.id).unwrap(), Some(1));
        assert_eq!(store.latest().unwrap(), 2);
        assert_eq!(
            store.active_threads().unwrap(),
            std::slice::from_ref(&second)
        );
        assert_eq!(
            store.thread_candidates("n").unwrap(),
            [updated.clone(), second]
        );
        assert_eq!(
            store.thread_candidates(&first.id.to_string()).unwrap(),
            [updated]
        );
        assert!(store.thread_candidates("absent").unwrap().is_empty());
    }

    #[test]
    fn a_thread_is_logged_only_when_readers_would_see_a_difference() {
        let mut store = Store::open(Path::new(":memory:"), u64::MAX).unwrap();
        let mut thread = example_thread();
        assert!(store.save_thread(&thread).unwrap().is_some());
        thread.updated_at += chrono::Duration::seconds(5);
        assert!(store.save_thread(&thread).unwrap().is_none());
        thread.state = hl_core::ThreadState::Working;
        assert!(store.save_thread(&thread).unwrap().is_some());
        assert_eq!(store.thread_start(thread.id).unwrap(), Some(0));
        let read = [("a.jsonl".to_owned(), 7), ("b.jsonl".to_owned(), 9)];
        assert!(store.save_progress(&thread, &read).unwrap().is_none());
        assert_eq!(store.log_position("a.jsonl").unwrap(), Some(7));
        assert_eq!(store.log_position("b.jsonl").unwrap(), Some(9));
        assert_eq!(store.threads().unwrap(), [thread]);
    }
}

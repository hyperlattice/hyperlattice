use hl_core::{
    ContextEntry, ContextScope, ContextUpdateKind, ContextUpdated, HandoffRecord, OwnershipRecord,
    RunBrief, SharedContext, VerificationStatus, WorkerLabel,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::json;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub type Result<T> = std::result::Result<T, ContextError>;

#[derive(Debug)]
pub enum ContextError {
    Io(std::io::Error),
    Sqlite(rusqlite::Error),
    Json(serde_json::Error),
    Type(rusqlite::types::FromSqlError),
    InvalidInput(String),
}

impl fmt::Display for ContextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "context store I/O failed: {error}"),
            Self::Sqlite(error) => write!(f, "context store database failed: {error}"),
            Self::Json(error) => write!(f, "context store encoding failed: {error}"),
            Self::Type(error) => write!(f, "context store type decoding failed: {error}"),
            Self::InvalidInput(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ContextError {}

impl From<std::io::Error> for ContextError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<rusqlite::Error> for ContextError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<serde_json::Error> for ContextError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

impl From<rusqlite::types::FromSqlError> for ContextError {
    fn from(error: rusqlite::types::FromSqlError) -> Self {
        Self::Type(error)
    }
}

const PREAMBLE_HANDOFF_LIMIT: usize = 3;
const BRIEF_PREAMBLE_PREVIEW_BYTES: usize = 4096;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct HandoffPreview {
    pub worker: WorkerLabel,
    pub verification_status: VerificationStatus,
    pub summary_preview: String,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ContextEntryPreview {
    pub key: String,
    pub value_preview: String,
    pub author_worker: Option<WorkerLabel>,
    pub version: u64,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OwnershipOverlap {
    pub worker: WorkerLabel,
    pub owned_glob: String,
    pub requested_glob: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OwnershipEditOverlap {
    pub worker: WorkerLabel,
    pub owned_glob: String,
    pub changed_file: String,
}

pub struct ContextStore {
    connection: Connection,
}

impl ContextStore {
    pub fn open(data_dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(data_dir)?;
        Self::open_database(data_dir.join("context.sqlite3"))
    }

    pub fn open_database(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let started = std::time::Instant::now();
        loop {
            match Self::initialize(path) {
                Ok(store) => return Ok(store),
                Err(ContextError::Sqlite(error))
                    if is_lock_contention(&error) && started.elapsed() < Duration::from_secs(5) =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn initialize(path: &Path) -> Result<Self> {
        ensure_private_file(path)?;
        let mut connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "synchronous", "NORMAL")?;
        connection.pragma_update(None, "foreign_keys", true)?;
        connection.pragma_update(None, "cache_size", -512)?;
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS briefs (
                scope TEXT PRIMARY KEY,
                goal TEXT NOT NULL,
                constraints_json TEXT NOT NULL,
                verification_json TEXT NOT NULL,
                preamble_preview TEXT NOT NULL DEFAULT '',
                updated_at INTEGER NOT NULL
            ) STRICT, WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS entries (
                scope TEXT NOT NULL,
                key TEXT NOT NULL,
                value TEXT NOT NULL,
                value_preview TEXT NOT NULL DEFAULT '',
                author_worker TEXT,
                version INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                PRIMARY KEY (scope, key)
            ) STRICT, WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS handoffs (
                scope TEXT NOT NULL,
                worker TEXT NOT NULL,
                summary TEXT NOT NULL,
                summary_preview TEXT NOT NULL DEFAULT '',
                changed_files_json TEXT NOT NULL,
                branch TEXT,
                verification_status TEXT NOT NULL,
                open_questions_json TEXT NOT NULL,
                updated_at INTEGER NOT NULL,
                PRIMARY KEY (scope, worker)
            ) STRICT, WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS ownership (
                scope TEXT NOT NULL,
                worker TEXT NOT NULL,
                worktree_path TEXT,
                branch TEXT,
                owned_globs_json TEXT NOT NULL,
                owned_globs_preview TEXT NOT NULL DEFAULT '',
                updated_at INTEGER NOT NULL,
                PRIMARY KEY (scope, worker)
            ) STRICT, WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS ownership_glob_index (
                scope TEXT NOT NULL,
                root_component TEXT NOT NULL,
                worker TEXT NOT NULL,
                glob_index INTEGER NOT NULL,
                literal_prefix TEXT NOT NULL,
                PRIMARY KEY (scope, root_component, worker, glob_index)
            ) STRICT, WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS context_events (
                id INTEGER PRIMARY KEY,
                scope TEXT NOT NULL,
                kind TEXT NOT NULL,
                key TEXT,
                worker TEXT,
                updated_at INTEGER NOT NULL
            ) STRICT;
            CREATE INDEX IF NOT EXISTS entries_key_versions
                ON entries(scope, key, version);
            CREATE INDEX IF NOT EXISTS context_events_scope_id
                ON context_events(scope, id);",
        )?;
        migrate_context_schema(&mut connection)?;
        connection.execute_batch(
            "CREATE INDEX IF NOT EXISTS briefs_scope_preamble
                ON briefs(scope, preamble_preview);
            CREATE INDEX IF NOT EXISTS entries_scope_preview
                ON entries(scope, key, value_preview, author_worker, version, updated_at);
            CREATE INDEX IF NOT EXISTS handoffs_scope_preamble
                ON handoffs(scope, updated_at DESC, worker, verification_status, summary_preview);
            CREATE INDEX IF NOT EXISTS ownership_scope_preamble
                ON ownership(scope, worker, owned_globs_preview);",
        )?;
        Ok(Self { connection })
    }

    pub fn set_brief(
        &mut self,
        scope: ContextScope,
        goal: &str,
        constraints: &[String],
        verification_commands: &[String],
    ) -> Result<RunBrief> {
        if goal.trim().is_empty() {
            return Err(invalid("brief goal cannot be empty"));
        }
        let scope_key = scope.storage_key();
        let now = now_ms();
        let constraints_json = serde_json::to_string(constraints)?;
        let verification_json = serde_json::to_string(verification_commands)?;
        let preamble_preview = brief_preamble_preview(goal, constraints, verification_commands);
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO briefs(scope, goal, constraints_json, verification_json, preamble_preview, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(scope) DO UPDATE SET
                goal = excluded.goal,
                constraints_json = excluded.constraints_json,
                verification_json = excluded.verification_json,
                preamble_preview = excluded.preamble_preview,
                updated_at = excluded.updated_at",
            params![
                scope_key,
                goal,
                constraints_json,
                verification_json,
                preamble_preview,
                now
            ],
        )?;
        insert_event(
            &transaction,
            &scope_key,
            ContextUpdateKind::Brief,
            None,
            None,
            now,
        )?;
        transaction.commit()?;
        Ok(RunBrief {
            goal: goal.to_owned(),
            constraints: constraints.to_owned(),
            verification_commands: verification_commands.to_owned(),
            updated_at: time(now),
        })
    }

    pub fn merge_brief(
        &mut self,
        scope: ContextScope,
        goal: &str,
        constraints: Option<&[String]>,
        verification_commands: Option<&[String]>,
    ) -> Result<RunBrief> {
        if goal.trim().is_empty() {
            return Err(invalid("brief goal cannot be empty"));
        }
        let scope_key = scope.storage_key();
        let now = now_ms();
        let constraints_json = constraints.map(serde_json::to_string).transpose()?;
        let verification_json = verification_commands
            .map(serde_json::to_string)
            .transpose()?;
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO briefs(scope, goal, constraints_json, verification_json, updated_at)
             VALUES (?1, ?2, COALESCE(?3, '[]'), COALESCE(?4, '[]'), ?5)
             ON CONFLICT(scope) DO UPDATE SET
                goal = excluded.goal,
                constraints_json = COALESCE(?3, briefs.constraints_json),
                verification_json = COALESCE(?4, briefs.verification_json),
                updated_at = excluded.updated_at",
            params![scope_key, goal, constraints_json, verification_json, now],
        )?;
        insert_event(
            &transaction,
            &scope_key,
            ContextUpdateKind::Brief,
            None,
            None,
            now,
        )?;
        let (goal, constraints_json, verification_json, updated_at) = transaction.query_row(
            "SELECT goal, constraints_json, verification_json, updated_at
             FROM briefs WHERE scope = ?1",
            params![scope_key],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            },
        )?;
        let constraints: Vec<String> = serde_json::from_str(&constraints_json)?;
        let verification_commands: Vec<String> = serde_json::from_str(&verification_json)?;
        let preamble_preview = brief_preamble_preview(&goal, &constraints, &verification_commands);
        transaction.execute(
            "UPDATE briefs SET preamble_preview = ?2 WHERE scope = ?1",
            params![scope_key, preamble_preview],
        )?;
        transaction.commit()?;
        Ok(RunBrief {
            goal,
            constraints,
            verification_commands,
            updated_at: time(updated_at),
        })
    }

    pub fn brief(&self, scope: ContextScope) -> Result<Option<RunBrief>> {
        self.connection
            .prepare_cached(
                "SELECT goal, constraints_json, verification_json, updated_at
                 FROM briefs WHERE scope = ?1",
            )?
            .query_row(params![scope.storage_key()], |row| {
                let constraints_json: String = row.get(1)?;
                let verification_json: String = row.get(2)?;
                Ok((
                    row.get::<_, String>(0)?,
                    constraints_json,
                    verification_json,
                    row.get::<_, i64>(3)?,
                ))
            })
            .optional()?
            .map(|(goal, constraints_json, verification_json, updated_at)| {
                Ok(RunBrief {
                    goal,
                    constraints: serde_json::from_str(&constraints_json)?,
                    verification_commands: serde_json::from_str(&verification_json)?,
                    updated_at: time(updated_at),
                })
            })
            .transpose()
    }

    pub fn set_entry(
        &mut self,
        scope: ContextScope,
        key: &str,
        value: &str,
        author_worker: Option<&WorkerLabel>,
    ) -> Result<ContextEntry> {
        validate_key(key)?;
        let scope_key = scope.storage_key();
        let author = author_worker.map(ToString::to_string);
        let now = now_ms();
        let transaction = self.connection.transaction()?;
        let version = transaction
            .prepare_cached(
                "INSERT INTO entries(scope, key, value, value_preview, author_worker, version, updated_at)
                 VALUES (?1, ?2, ?3, ?6, ?4, 1, ?5)
                 ON CONFLICT(scope, key) DO UPDATE SET
                    value = excluded.value,
                    value_preview = excluded.value_preview,
                    author_worker = excluded.author_worker,
                    version = entries.version + 1,
                    updated_at = excluded.updated_at
                 RETURNING version",
            )?
            .query_row(
                params![scope_key, key, value, author, now, inline_preview(value)],
                |row| row.get::<_, i64>(0),
            )? as u64;
        insert_event(
            &transaction,
            &scope_key,
            ContextUpdateKind::Entry,
            Some(key),
            author.as_deref(),
            now,
        )?;
        transaction.commit()?;
        Ok(ContextEntry {
            key: key.to_owned(),
            value: value.to_owned(),
            author_worker: author_worker.cloned(),
            version,
            updated_at: time(now),
        })
    }

    pub fn set_entries(
        &mut self,
        scope: ContextScope,
        entries: impl IntoIterator<Item = (String, String)>,
        author_worker: Option<&WorkerLabel>,
    ) -> Result<usize> {
        let scope_key = scope.storage_key();
        let author = author_worker.map(ToString::to_string);
        let now = now_ms();
        let transaction = self.connection.transaction()?;
        let mut count = 0usize;
        {
            let mut upsert = transaction.prepare(
                "INSERT INTO entries(scope, key, value, value_preview, author_worker, version, updated_at)
                 VALUES (?1, ?2, ?3, ?6, ?4, 1, ?5)
                 ON CONFLICT(scope, key) DO UPDATE SET
                    value = excluded.value,
                    value_preview = excluded.value_preview,
                    author_worker = excluded.author_worker,
                    version = entries.version + 1,
                    updated_at = excluded.updated_at",
            )?;
            let mut event = transaction.prepare(
                "INSERT INTO context_events(scope, kind, key, worker, updated_at)
                 VALUES (?1, 'entry', ?2, ?3, ?4)",
            )?;
            for (key, value) in entries {
                validate_key(&key)?;
                upsert.execute(params![
                    scope_key,
                    key,
                    value,
                    author,
                    now,
                    inline_preview(&value)
                ])?;
                event.execute(params![scope_key, key, author, now])?;
                count += 1;
            }
        }
        transaction.commit()?;
        Ok(count)
    }

    pub fn entry(&self, scope: ContextScope, key: &str) -> Result<Option<ContextEntry>> {
        validate_key(key)?;
        self.connection
            .prepare_cached(
                "SELECT key, value, author_worker, version, updated_at
                 FROM entries WHERE scope = ?1 AND key = ?2",
            )?
            .query_row(params![scope.storage_key(), key], entry_row)
            .optional()
            .map_err(Into::into)
    }

    pub fn entries(&self, scope: ContextScope) -> Result<Vec<ContextEntry>> {
        self.fold_entries(scope, Vec::new(), |mut entries, entry| {
            entries.push(entry);
            entries
        })
    }

    pub fn fold_entry_keys<T>(
        &self,
        scope: ContextScope,
        init: T,
        mut fold: impl FnMut(T, &str, u64) -> T,
    ) -> Result<T> {
        let mut statement = self
            .connection
            .prepare_cached("SELECT key, version FROM entries WHERE scope = ?1 ORDER BY key")?;
        let mut rows = statement.query(params![scope.storage_key()])?;
        let mut acc = init;
        while let Some(row) = rows.next()? {
            let key = row.get_ref(0)?.as_str()?;
            let version = row.get_ref(1)?.as_i64()? as u64;
            acc = fold(acc, key, version);
        }
        Ok(acc)
    }

    pub fn fold_entry_previews<T>(
        &self,
        scope: ContextScope,
        init: T,
        mut fold: impl FnMut(T, ContextEntryPreview) -> T,
    ) -> Result<T> {
        let mut statement = self.connection.prepare_cached(
            "SELECT key, value_preview, author_worker, version, updated_at
             FROM entries WHERE scope = ?1 ORDER BY key",
        )?;
        let mut rows = statement.query(params![scope.storage_key()])?;
        let mut acc = init;
        while let Some(row) = rows.next()? {
            acc = fold(
                acc,
                ContextEntryPreview {
                    key: row.get(0)?,
                    value_preview: row.get(1)?,
                    author_worker: row.get::<_, Option<String>>(2)?.map(WorkerLabel::new),
                    version: row.get::<_, i64>(3)? as u64,
                    updated_at: time(row.get::<_, i64>(4)?),
                },
            );
        }
        Ok(acc)
    }

    pub fn fold_entries<T>(
        &self,
        scope: ContextScope,
        init: T,
        mut fold: impl FnMut(T, ContextEntry) -> T,
    ) -> Result<T> {
        let mut statement = self.connection.prepare_cached(
            "SELECT key, value, author_worker, version, updated_at
             FROM entries WHERE scope = ?1 ORDER BY key",
        )?;
        let mut rows = statement.query(params![scope.storage_key()])?;
        let mut acc = init;
        while let Some(row) = rows.next()? {
            acc = fold(acc, entry_row(row)?);
        }
        Ok(acc)
    }

    pub fn record_handoff(&mut self, scope: ContextScope, handoff: &HandoffRecord) -> Result<()> {
        self.record_handoff_with_overlaps(scope, handoff)
            .map(|_| ())
    }

    pub fn record_handoff_with_overlaps(
        &mut self,
        scope: ContextScope,
        handoff: &HandoffRecord,
    ) -> Result<Vec<OwnershipEditOverlap>> {
        if handoff.worker.0.trim().is_empty() {
            return Err(invalid("handoff worker cannot be empty"));
        }
        if handoff.summary.trim().is_empty() {
            return Err(invalid("handoff summary cannot be empty"));
        }
        let scope_key = scope.storage_key();
        let now = now_ms();
        let changed_files_json = serde_json::to_string(&handoff.changed_files)?;
        let open_questions_json = serde_json::to_string(&handoff.open_questions)?;
        let status = status_name(handoff.verification_status);
        let summary_preview = handoff_preview(&handoff.summary);
        let worker = handoff.worker.to_string();
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let overlaps = ownership_edit_overlaps_in(
            &transaction,
            scope,
            &handoff.changed_files,
            Some(&handoff.worker),
        )?;
        transaction.execute(
            "INSERT INTO handoffs(
                scope, worker, summary, summary_preview, changed_files_json, branch,
                verification_status, open_questions_json, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(scope, worker) DO UPDATE SET
                summary = excluded.summary,
                summary_preview = excluded.summary_preview,
                changed_files_json = excluded.changed_files_json,
                branch = excluded.branch,
                verification_status = excluded.verification_status,
                open_questions_json = excluded.open_questions_json,
                updated_at = excluded.updated_at",
            params![
                scope_key,
                worker,
                handoff.summary,
                summary_preview,
                changed_files_json,
                handoff.branch,
                status,
                open_questions_json,
                now
            ],
        )?;
        insert_event(
            &transaction,
            &scope_key,
            ContextUpdateKind::Handoff,
            None,
            Some(&worker),
            now,
        )?;
        transaction.commit()?;
        Ok(overlaps)
    }

    pub fn handoffs(&self, scope: ContextScope) -> Result<Vec<HandoffRecord>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT worker, summary, changed_files_json, branch, verification_status,
                    open_questions_json, updated_at
             FROM handoffs WHERE scope = ?1 ORDER BY worker",
        )?;
        let rows = statement.query_map(params![scope.storage_key()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })?;
        rows.map(|row| {
            let (worker, summary, files, branch, status, questions, updated_at) = row?;
            Ok(HandoffRecord {
                worker: WorkerLabel::new(worker),
                summary,
                changed_files: serde_json::from_str(&files)?,
                branch,
                verification_status: parse_status(&status)?,
                open_questions: serde_json::from_str(&questions)?,
                updated_at: time(updated_at),
            })
        })
        .collect()
    }

    pub fn fold_handoffs<T>(
        &self,
        scope: ContextScope,
        limit: usize,
        init: T,
        mut fold: impl FnMut(T, HandoffRecord) -> T,
    ) -> Result<T> {
        let limit = limit.min(i64::MAX as usize) as i64;
        let mut statement = self.connection.prepare_cached(
            "SELECT worker, summary, changed_files_json, branch, verification_status,
                    open_questions_json, updated_at
             FROM handoffs WHERE scope = ?1
             ORDER BY updated_at DESC, worker
             LIMIT ?2",
        )?;
        let mut rows = statement.query(params![scope.storage_key(), limit])?;
        let mut acc = init;
        while let Some(row) = rows.next()? {
            let worker: String = row.get(0)?;
            let summary: String = row.get(1)?;
            let files: String = row.get(2)?;
            let branch: Option<String> = row.get(3)?;
            let status: String = row.get(4)?;
            let questions: String = row.get(5)?;
            let updated_at: i64 = row.get(6)?;
            acc = fold(
                acc,
                HandoffRecord {
                    worker: WorkerLabel::new(worker),
                    summary,
                    changed_files: serde_json::from_str(&files)?,
                    branch,
                    verification_status: parse_status(&status)?,
                    open_questions: serde_json::from_str(&questions)?,
                    updated_at: time(updated_at),
                },
            );
        }
        Ok(acc)
    }

    pub fn set_ownership(
        &mut self,
        scope: ContextScope,
        ownership: &OwnershipRecord,
    ) -> Result<()> {
        self.claim_ownership(scope, ownership).map(|_| ())
    }

    pub fn claim_ownership(
        &mut self,
        scope: ContextScope,
        ownership: &OwnershipRecord,
    ) -> Result<Vec<OwnershipOverlap>> {
        if ownership.worker.0.trim().is_empty() {
            return Err(invalid("ownership worker cannot be empty"));
        }
        let scope_key = scope.storage_key();
        let now = now_ms();
        let globs_json = serde_json::to_string(&ownership.owned_globs)?;
        for glob in &ownership.owned_globs {
            if glob.trim().is_empty() {
                return Err(invalid("ownership glob cannot be empty"));
            }
            if globset::Glob::new(glob).is_err() {
                return Err(invalid("ownership glob is invalid"));
            }
        }
        let globs_preview = inline_preview(&ownership.owned_globs.join(", "));
        let worktree_path = ownership
            .worktree_path
            .as_ref()
            .map(|path| {
                let path = if path.is_absolute() {
                    path.clone()
                } else {
                    std::env::current_dir()?.join(path)
                };
                let path = std::fs::canonicalize(&path)
                    .unwrap_or_else(|_| normalize_path_components(&path));
                path.to_str()
                    .map(str::to_owned)
                    .ok_or_else(|| invalid("ownership worktree path must be valid UTF-8"))
            })
            .transpose()?;
        let worker = ownership.worker.to_string();
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let overlaps = ownership_overlaps_in(
            &transaction,
            scope,
            &ownership.owned_globs,
            Some(&ownership.worker),
        )?;
        transaction.execute(
            "INSERT INTO ownership(
                scope, worker, worktree_path, branch, owned_globs_json,
                owned_globs_preview, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(scope, worker) DO UPDATE SET
                worktree_path = excluded.worktree_path,
                branch = excluded.branch,
                owned_globs_json = excluded.owned_globs_json,
                owned_globs_preview = excluded.owned_globs_preview,
                updated_at = excluded.updated_at",
            params![
                scope_key,
                worker,
                worktree_path,
                ownership.branch,
                globs_json,
                globs_preview,
                now
            ],
        )?;
        transaction.execute(
            "DELETE FROM ownership_glob_index WHERE scope = ?1 AND worker = ?2",
            params![scope_key, worker],
        )?;
        insert_ownership_index_rows(&transaction, &scope_key, &worker, &ownership.owned_globs)?;
        insert_event(
            &transaction,
            &scope_key,
            ContextUpdateKind::Ownership,
            None,
            Some(&worker),
            now,
        )?;
        transaction.commit()?;
        Ok(overlaps)
    }

    pub fn ownership(&self, scope: ContextScope) -> Result<Vec<OwnershipRecord>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT worker, worktree_path, branch, owned_globs_json, updated_at
             FROM ownership WHERE scope = ?1 ORDER BY worker",
        )?;
        let rows = statement.query_map(params![scope.storage_key()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?;
        rows.map(|row| {
            let (worker, worktree, branch, globs, updated_at) = row?;
            Ok(OwnershipRecord {
                worker: WorkerLabel::new(worker),
                worktree_path: worktree.map(PathBuf::from),
                branch,
                owned_globs: serde_json::from_str(&globs)?,
                updated_at: time(updated_at),
            })
        })
        .collect()
    }

    pub fn fold_ownership<T>(
        &self,
        scope: ContextScope,
        init: T,
        mut fold: impl FnMut(T, OwnershipRecord) -> T,
    ) -> Result<T> {
        let mut statement = self.connection.prepare_cached(
            "SELECT worker, worktree_path, branch, owned_globs_json, updated_at
             FROM ownership WHERE scope = ?1 ORDER BY worker",
        )?;
        let mut rows = statement.query(params![scope.storage_key()])?;
        let mut acc = init;
        while let Some(row) = rows.next()? {
            let worker: String = row.get(0)?;
            let worktree: Option<String> = row.get(1)?;
            let branch: Option<String> = row.get(2)?;
            let globs: String = row.get(3)?;
            let updated_at: i64 = row.get(4)?;
            acc = fold(
                acc,
                OwnershipRecord {
                    worker: WorkerLabel::new(worker),
                    worktree_path: worktree.map(PathBuf::from),
                    branch,
                    owned_globs: serde_json::from_str(&globs)?,
                    updated_at: time(updated_at),
                },
            );
        }
        Ok(acc)
    }

    /// Returns conservative potential overlaps. Wildcard-heavy patterns can produce false
    /// positives, which are surfaced as warnings rather than hard conflicts.
    pub fn ownership_overlaps(
        &self,
        scope: ContextScope,
        requested_globs: &[String],
        exclude_worker: Option<&WorkerLabel>,
    ) -> Result<Vec<OwnershipOverlap>> {
        ownership_overlaps_in(&self.connection, scope, requested_globs, exclude_worker)
    }

    pub fn ownership_edit_overlaps(
        &self,
        scope: ContextScope,
        changed_files: &[PathBuf],
        exclude_worker: Option<&WorkerLabel>,
    ) -> Result<Vec<OwnershipEditOverlap>> {
        ownership_edit_overlaps_in(&self.connection, scope, changed_files, exclude_worker)
    }

    pub fn shared_context(&self, scope: ContextScope) -> Result<SharedContext> {
        Ok(SharedContext {
            brief: self.brief(scope)?,
            entries: self.entries(scope)?,
            handoffs: self.handoffs(scope)?,
            ownership: self.ownership(scope)?,
        })
    }

    pub fn updates_since(
        &self,
        scope: ContextScope,
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdated>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT id, kind, key, worker, updated_at
             FROM context_events
             WHERE scope = ?1 AND id > ?2
             ORDER BY id
             LIMIT ?3",
        )?;
        let rows = statement.query_map(
            params![scope.storage_key(), after_sequence as i64, limit as i64],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            },
        )?;
        rows.map(|row| {
            let (sequence, kind, key, worker, updated_at) = row?;
            Ok(ContextUpdated {
                sequence: sequence as u64,
                scope,
                kind: parse_update_kind(&kind)?,
                key,
                worker: worker.map(WorkerLabel::new),
                updated_at: time(updated_at),
            })
        })
        .collect()
    }

    pub fn latest_sequence(&self, scope: ContextScope) -> Result<u64> {
        let sequence: Option<i64> = self.connection.query_row(
            "SELECT MAX(id) FROM context_events WHERE scope = ?1",
            params![scope.storage_key()],
            |row| row.get(0),
        )?;
        Ok(sequence.unwrap_or(0) as u64)
    }

    pub fn handoff_previews(
        &self,
        scope: ContextScope,
        limit: usize,
    ) -> Result<Vec<HandoffPreview>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT worker, verification_status, summary_preview, updated_at
             FROM handoffs
             WHERE scope = ?1
             ORDER BY updated_at DESC, worker
             LIMIT ?2",
        )?;
        let rows = statement.query_map(params![scope.storage_key(), limit as i64], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;
        rows.map(|row| {
            let (worker, status, summary, updated_at) = row?;
            Ok(HandoffPreview {
                worker: WorkerLabel::new(worker),
                verification_status: parse_status(&status)?,
                summary_preview: inline_text(&summary),
                updated_at: time(updated_at),
            })
        })
        .collect()
    }

    pub fn render_preamble(&self, scope: ContextScope, max_bytes: usize) -> Result<String> {
        let mut output = String::with_capacity(max_bytes.min(4096));
        push_bounded(&mut output, "# Shared context\n", max_bytes);
        push_bounded(&mut output, &format!("Scope: {scope}\n"), max_bytes);
        let brief_preview = if max_bytes <= BRIEF_PREAMBLE_PREVIEW_BYTES {
            self.connection
                .prepare_cached(
                    "SELECT preamble_preview FROM briefs INDEXED BY briefs_scope_preamble WHERE scope = ?1",
                )?
                .query_row(params![scope.storage_key()], |row| {
                    row.get::<_, String>(0)
                })
                .optional()?
        } else {
            None
        };
        if let Some(brief_preview) = brief_preview {
            push_bounded(&mut output, &brief_preview, max_bytes);
        } else if let Some(brief) = self.brief(scope)? {
            push_brief_preamble(
                &mut output,
                &brief.goal,
                &brief.constraints,
                &brief.verification_commands,
                max_bytes,
            );
        }
        let mut ownership_statement = self.connection.prepare_cached(
            "SELECT worker, owned_globs_preview FROM ownership WHERE scope = ?1 ORDER BY worker",
        )?;
        let mut ownership_rows = ownership_statement.query(params![scope.storage_key()])?;
        let mut wrote_ownership = false;
        while output.len() < max_bytes {
            let Some(row) = ownership_rows.next()? else {
                break;
            };
            if !wrote_ownership {
                push_bounded(&mut output, "Owned paths:\n", max_bytes);
                wrote_ownership = true;
            }
            let worker = row.get_ref(0)?.as_str()?;
            let globs = row.get_ref(1)?.as_str()?;
            push_bounded(&mut output, &format!("- {worker}: {globs}\n"), max_bytes);
        }
        let handoffs = self.handoff_previews(scope, PREAMBLE_HANDOFF_LIMIT)?;
        if !handoffs.is_empty() {
            push_bounded(&mut output, "Recent handoffs:\n", max_bytes);
            for handoff in handoffs {
                push_bounded(
                    &mut output,
                    &format!(
                        "- {} [{}]: {}\n",
                        handoff.worker,
                        status_name(handoff.verification_status),
                        handoff.summary_preview
                    ),
                    max_bytes,
                );
            }
        }
        let scope_selection = match scope {
            ContextScope::Run(run) => format!("--run {run}"),
            ContextScope::Project(project) => format!("--project {project}"),
        };
        push_bounded(
            &mut output,
            &format!(
                "Context keys (fetch values on demand with `hyperlattice context get <key> {scope_selection}`):\n"
            ),
            max_bytes,
        );
        let mut statement = self
            .connection
            .prepare_cached("SELECT key, version FROM entries WHERE scope = ?1 ORDER BY key")?;
        let mut rows = statement.query(params![scope.storage_key()])?;
        while output.len() < max_bytes {
            let Some(row) = rows.next()? else {
                break;
            };
            let key = row.get_ref(0)?.as_str()?;
            let version = row.get_ref(1)?.as_i64()?;
            push_bounded(&mut output, &format!("- {key} (v{version})\n"), max_bytes);
        }
        Ok(output)
    }
}

fn brief_preamble_preview(
    goal: &str,
    constraints: &[String],
    verification_commands: &[String],
) -> String {
    let mut output = String::new();
    push_brief_preamble(
        &mut output,
        goal,
        constraints,
        verification_commands,
        BRIEF_PREAMBLE_PREVIEW_BYTES,
    );
    output
}

fn push_brief_preamble(
    output: &mut String,
    goal: &str,
    constraints: &[String],
    verification_commands: &[String],
    max_bytes: usize,
) {
    push_bounded(output, "Goal: ", max_bytes);
    push_bounded(output, goal, max_bytes);
    push_bounded(output, "\n", max_bytes);
    if !constraints.is_empty() {
        push_bounded(output, "Constraints:\n", max_bytes);
        for constraint in constraints {
            push_bounded(output, "- ", max_bytes);
            push_bounded(output, constraint, max_bytes);
            push_bounded(output, "\n", max_bytes);
        }
    }
    if !verification_commands.is_empty() {
        push_bounded(output, "Verification commands:\n", max_bytes);
        for command in verification_commands {
            push_bounded(output, "- ", max_bytes);
            push_bounded(output, command, max_bytes);
            push_bounded(output, "\n", max_bytes);
        }
    }
}

fn table_has_column(connection: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut statement = connection.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        if row.get::<_, String>(1)? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

fn ownership_overlaps_in(
    connection: &Connection,
    scope: ContextScope,
    requested_globs: &[String],
    exclude_worker: Option<&WorkerLabel>,
) -> Result<Vec<OwnershipOverlap>> {
    let scope_key = scope.storage_key();
    let mut overlaps = Vec::new();
    let mut candidates = connection.prepare_cached(
        "SELECT worker, glob_index, literal_prefix
         FROM (
            SELECT worker, glob_index, literal_prefix
            FROM ownership_glob_index
            WHERE scope = ?1 AND ?2 <> '' AND root_component = ?2
            UNION ALL
            SELECT worker, glob_index, literal_prefix
            FROM ownership_glob_index
            WHERE scope = ?1 AND ?2 <> '' AND root_component = ''
            UNION ALL
            SELECT worker, glob_index, literal_prefix
            FROM ownership_glob_index
            WHERE scope = ?1 AND ?2 = ''
         )
         ORDER BY worker, glob_index",
    )?;
    let mut ownership = connection.prepare_cached(
        "SELECT json_extract(owned_globs_json, ?3)
         FROM ownership WHERE scope = ?1 AND worker = ?2",
    )?;
    for requested_glob in requested_globs {
        if requested_glob.trim().is_empty() {
            return Err(invalid("ownership glob cannot be empty"));
        }
        let requested_prefix = ownership_literal_prefix(requested_glob);
        let requested_root = ownership_root_component(&requested_prefix);
        let mut rows = candidates.query(params![scope_key, requested_root])?;
        while let Some(row) = rows.next()? {
            let worker = row.get::<_, String>(0)?;
            if exclude_worker.is_some_and(|excluded| excluded.0 == worker) {
                continue;
            }
            let glob_index = row.get::<_, i64>(1)? as usize;
            let owned_prefix = row.get::<_, String>(2)?;
            if !literal_prefixes_overlap(&requested_prefix, &owned_prefix) {
                continue;
            }
            let json_path = format!("$[{glob_index}]");
            let owned_glob = ownership
                .query_row(params![scope_key, worker, json_path], |ownership_row| {
                    ownership_row.get::<_, Option<String>>(0)
                });
            let Ok(Some(owned_glob)) = owned_glob else {
                continue;
            };
            if !overlaps.iter().any(|overlap: &OwnershipOverlap| {
                overlap.worker.0 == worker
                    && overlap.owned_glob == owned_glob
                    && overlap.requested_glob == *requested_glob
            }) {
                overlaps.push(OwnershipOverlap {
                    worker: WorkerLabel::new(worker),
                    owned_glob,
                    requested_glob: requested_glob.clone(),
                });
            }
        }
    }
    overlaps.sort_by(|first, second| {
        (&first.worker.0, &first.owned_glob, &first.requested_glob).cmp(&(
            &second.worker.0,
            &second.owned_glob,
            &second.requested_glob,
        ))
    });
    Ok(overlaps)
}

fn normalize_path_components(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            component => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

fn normalized_changed_file(path: &Path) -> Result<String> {
    let mut components = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::Prefix(prefix) => components.push(
                prefix
                    .as_os_str()
                    .to_str()
                    .ok_or_else(|| invalid("changed file path must be valid UTF-8"))?
                    .to_owned(),
            ),
            std::path::Component::RootDir => components.push(String::new()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => components.push("..".to_owned()),
            std::path::Component::Normal(part) => components.push(
                part.to_str()
                    .ok_or_else(|| invalid("changed file path must be valid UTF-8"))?
                    .to_owned(),
            ),
        }
    }
    let normalized = components.join("/");
    if normalized.trim().is_empty() {
        return Err(invalid("changed file path cannot be empty"));
    }
    Ok(normalized)
}

fn normalized_glob_pattern(glob: &str) -> String {
    glob.split('/')
        .filter(|component| *component != ".")
        .collect::<Vec<_>>()
        .join("/")
}

fn ownership_edit_overlaps_in(
    connection: &Connection,
    scope: ContextScope,
    changed_files: &[PathBuf],
    exclude_worker: Option<&WorkerLabel>,
) -> Result<Vec<OwnershipEditOverlap>> {
    let scope_key = scope.storage_key();
    let mut overlaps = Vec::new();
    let mut candidates = connection.prepare_cached(
        "SELECT worker, glob_index, literal_prefix
         FROM (
            SELECT worker, glob_index, literal_prefix
            FROM ownership_glob_index
            WHERE scope = ?1 AND ?2 <> '' AND root_component = ?2
            UNION ALL
            SELECT worker, glob_index, literal_prefix
            FROM ownership_glob_index
            WHERE scope = ?1 AND ?2 <> '' AND root_component = ''
            UNION ALL
            SELECT worker, glob_index, literal_prefix
            FROM ownership_glob_index
            WHERE scope = ?1 AND ?2 = ''
         )
         ORDER BY worker, glob_index",
    )?;
    let mut ownership = connection.prepare_cached(
        "SELECT json_extract(owned_globs_json, ?3), worktree_path
         FROM ownership WHERE scope = ?1 AND worker = ?2",
    )?;
    for changed_path in changed_files {
        let changed_file = normalized_changed_file(changed_path)?;
        let changed_prefix = if changed_path.is_absolute() {
            String::new()
        } else {
            ownership_literal_prefix(&changed_file)
        };
        let changed_root = ownership_root_component(&changed_prefix);
        let mut rows = candidates.query(params![scope_key, changed_root])?;
        while let Some(row) = rows.next()? {
            let worker = row.get::<_, String>(0)?;
            if exclude_worker.is_some_and(|excluded| excluded.0 == worker) {
                continue;
            }
            let glob_index = row.get::<_, i64>(1)? as usize;
            let owned_prefix = row.get::<_, String>(2)?;
            if !literal_prefixes_overlap(&changed_prefix, &owned_prefix) {
                continue;
            }
            let json_path = format!("$[{glob_index}]");
            let owned_row =
                ownership.query_row(params![scope_key, worker, json_path], |ownership_row| {
                    Ok((
                        ownership_row.get::<_, Option<String>>(0)?,
                        ownership_row.get::<_, Option<String>>(1)?,
                    ))
                });
            let Ok((Some(owned_glob), worktree_path)) = owned_row else {
                continue;
            };
            let matcher = globset::Glob::new(&normalized_glob_pattern(&owned_glob))
                .map(|glob| glob.compile_matcher())
                .ok();
            let Some(matcher) = matcher else {
                continue;
            };
            let matches_worktree_relative = changed_path.is_absolute()
                && worktree_path.as_deref().is_some_and(|worktree| {
                    changed_path
                        .strip_prefix(worktree)
                        .ok()
                        .and_then(|relative| normalized_changed_file(relative).ok())
                        .is_some_and(|relative| matcher.is_match(relative))
                });
            if !matcher.is_match(&changed_file) && !matches_worktree_relative {
                continue;
            }
            if !overlaps.iter().any(|overlap: &OwnershipEditOverlap| {
                overlap.worker.0 == worker
                    && overlap.owned_glob == owned_glob
                    && overlap.changed_file == changed_file
            }) {
                overlaps.push(OwnershipEditOverlap {
                    worker: WorkerLabel::new(worker),
                    owned_glob,
                    changed_file: changed_file.clone(),
                });
            }
        }
    }
    overlaps.sort_by(|first, second| {
        (&first.worker.0, &first.owned_glob, &first.changed_file).cmp(&(
            &second.worker.0,
            &second.owned_glob,
            &second.changed_file,
        ))
    });
    Ok(overlaps)
}

fn cap_utf8(value: &str, max_bytes: usize) -> &str {
    if value.len() <= max_bytes {
        return value;
    }
    let mut end = max_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

fn ownership_literal_prefix(glob: &str) -> String {
    let normalized = glob.strip_prefix("./").unwrap_or(glob);
    let mut components = Vec::new();
    for component in normalized.split('/') {
        if component.is_empty()
            || component
                .chars()
                .any(|character| matches!(character, '*' | '?' | '[' | ']' | '{' | '}'))
        {
            break;
        }
        if component != "." {
            components.push(component);
        }
    }
    cap_utf8(&components.join("/"), 256).to_owned()
}

fn ownership_root_component(literal_prefix: &str) -> &str {
    literal_prefix.split('/').next().unwrap_or("")
}

fn literal_prefixes_overlap(first: &str, second: &str) -> bool {
    first.is_empty()
        || second.is_empty()
        || first == second
        || first
            .strip_prefix(second)
            .is_some_and(|rest| rest.starts_with('/'))
        || second
            .strip_prefix(first)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn insert_ownership_index_rows(
    connection: &Connection,
    scope: &str,
    worker: &str,
    globs: &[String],
) -> Result<()> {
    let mut statement = connection.prepare_cached(
        "INSERT INTO ownership_glob_index(
            scope, root_component, worker, glob_index, literal_prefix
         ) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for (index, glob) in globs.iter().enumerate() {
        let literal_prefix = ownership_literal_prefix(glob);
        statement.execute(params![
            scope,
            ownership_root_component(&literal_prefix),
            worker,
            index as i64,
            literal_prefix,
        ])?;
    }
    Ok(())
}

fn table_exists(connection: &Connection, table: &str) -> Result<bool> {
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            params![table],
            |row| row.get(0),
        )
        .map_err(Into::into)
}

fn migrate_context_schema(connection: &mut Connection) -> Result<()> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = transaction.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version >= 5 {
        transaction.commit()?;
        return Ok(());
    }

    if version < 1 && table_exists(&transaction, "handoffs")? {
        if !table_has_column(&transaction, "handoffs", "summary_preview")? {
            transaction.execute_batch(
                "ALTER TABLE handoffs ADD COLUMN summary_preview TEXT NOT NULL DEFAULT '';",
            )?;
        }
        transaction.execute(
            "UPDATE handoffs SET summary_preview = substr(summary, 1, 160)
             WHERE summary_preview = '' AND summary <> ''",
            [],
        )?;
    }

    if table_exists(&transaction, "ownership")? {
        if !table_has_column(&transaction, "ownership", "owned_globs_preview")? {
            transaction.execute_batch(
                "ALTER TABLE ownership ADD COLUMN owned_globs_preview TEXT NOT NULL DEFAULT '';",
            )?;
        }
        transaction.execute(
            "UPDATE ownership
             SET owned_globs_preview = COALESCE(substr((
                 SELECT group_concat(value, ', ')
                 FROM json_each(ownership.owned_globs_json)
             ), 1, 160), '')
             WHERE owned_globs_preview = '' AND owned_globs_json <> ''",
            [],
        )?;
    }
    transaction.execute_batch(
        "CREATE TABLE IF NOT EXISTS ownership_glob_index (
            scope TEXT NOT NULL,
            root_component TEXT NOT NULL,
            worker TEXT NOT NULL,
            glob_index INTEGER NOT NULL,
            literal_prefix TEXT NOT NULL,
            PRIMARY KEY (scope, root_component, worker, glob_index)
        ) STRICT, WITHOUT ROWID;",
    )?;
    if version < 3 && table_exists(&transaction, "ownership")? {
        transaction.execute("DELETE FROM ownership_glob_index", [])?;
        let keys: Vec<(String, String)> = {
            let mut statement = transaction
                .prepare("SELECT scope, worker FROM ownership ORDER BY scope, worker")?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        for (scope, worker) in keys {
            let globs_json: String = transaction.query_row(
                "SELECT owned_globs_json FROM ownership WHERE scope = ?1 AND worker = ?2",
                params![scope, worker],
                |row| row.get(0),
            )?;
            let globs: Vec<String> = serde_json::from_str(&globs_json)?;
            insert_ownership_index_rows(&transaction, &scope, &worker, &globs)?;
        }
    }
    if version < 4 && table_exists(&transaction, "entries")? {
        if !table_has_column(&transaction, "entries", "value_preview")? {
            transaction.execute_batch(
                "ALTER TABLE entries ADD COLUMN value_preview TEXT NOT NULL DEFAULT '';",
            )?;
        }
        let keys: Vec<(String, String)> = {
            let mut statement =
                transaction.prepare("SELECT scope, key FROM entries ORDER BY scope, key")?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        for (scope, key) in keys {
            let value: String = transaction.query_row(
                "SELECT value FROM entries WHERE scope = ?1 AND key = ?2",
                params![scope, key],
                |row| row.get(0),
            )?;
            transaction.execute(
                "UPDATE entries SET value_preview = ?3 WHERE scope = ?1 AND key = ?2",
                params![scope, key, inline_preview(&value)],
            )?;
        }
    }
    if version < 5 && table_exists(&transaction, "briefs")? {
        if !table_has_column(&transaction, "briefs", "preamble_preview")? {
            transaction.execute_batch(
                "ALTER TABLE briefs ADD COLUMN preamble_preview TEXT NOT NULL DEFAULT '';",
            )?;
        }
        let scopes: Vec<String> = {
            let mut statement = transaction.prepare("SELECT scope FROM briefs ORDER BY scope")?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        for scope in scopes {
            let (goal, constraints_json, verification_json): (String, String, String) = transaction
                .query_row(
                    "SELECT goal, constraints_json, verification_json FROM briefs WHERE scope = ?1",
                    params![scope],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?;
            let constraints: Vec<String> = serde_json::from_str(&constraints_json)?;
            let verification_commands: Vec<String> = serde_json::from_str(&verification_json)?;
            let preview = brief_preamble_preview(&goal, &constraints, &verification_commands);
            transaction.execute(
                "UPDATE briefs SET preamble_preview = ?2 WHERE scope = ?1",
                params![scope, preview],
            )?;
        }
    }
    transaction.pragma_update(None, "user_version", 5)?;
    transaction.commit()?;
    Ok(())
}

fn ensure_private_file(path: &Path) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn is_lock_contention(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked,
                ..
            },
            _
        )
    )
}

fn invalid(message: &str) -> ContextError {
    ContextError::InvalidInput(message.to_owned())
}

fn validate_key(key: &str) -> Result<()> {
    if key.trim().is_empty() {
        return Err(invalid("context key cannot be empty"));
    }
    if key.chars().any(char::is_control) {
        return Err(invalid("context key cannot contain control characters"));
    }
    Ok(())
}

fn insert_event(
    transaction: &Transaction<'_>,
    scope: &str,
    kind: ContextUpdateKind,
    key: Option<&str>,
    worker: Option<&str>,
    updated_at: i64,
) -> Result<()> {
    transaction
        .prepare_cached(
            "INSERT INTO context_events(scope, kind, key, worker, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?
        .execute(params![
            scope,
            update_kind_name(kind),
            key,
            worker,
            updated_at
        ])?;
    Ok(())
}

fn entry_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ContextEntry> {
    Ok(ContextEntry {
        key: row.get(0)?,
        value: row.get(1)?,
        author_worker: row.get::<_, Option<String>>(2)?.map(WorkerLabel::new),
        version: row.get::<_, i64>(3)? as u64,
        updated_at: time(row.get(4)?),
    })
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn time(ms: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default()
}

fn inline_text(text: &str) -> String {
    let mut inlined = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\r' {
            if characters.peek() == Some(&'\n') {
                characters.next();
            }
            inlined.push(' ');
        } else if character == '\n'
            || character == '\t'
            || character == '\u{2028}'
            || character == '\u{2029}'
        {
            inlined.push(' ');
        } else if character.is_control() {
            inlined.push('\u{fffd}');
        } else {
            inlined.push(character);
        }
    }
    inlined
}

fn inline_preview(text: &str) -> String {
    inline_text(&text.chars().take(160).collect::<String>())
}

fn handoff_preview(summary: &str) -> String {
    inline_preview(summary)
}

fn push_bounded(output: &mut String, text: &str, max_bytes: usize) {
    let remaining = max_bytes.saturating_sub(output.len());
    if remaining == 0 {
        return;
    }
    if text.len() <= remaining {
        output.push_str(text);
        return;
    }
    let mut end = remaining;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    output.push_str(&text[..end]);
}

fn status_name(status: VerificationStatus) -> &'static str {
    match status {
        VerificationStatus::Ok => "ok",
        VerificationStatus::Blocked => "blocked",
        VerificationStatus::Failed => "failed",
    }
}

fn parse_status(status: &str) -> Result<VerificationStatus> {
    match status {
        "ok" => Ok(VerificationStatus::Ok),
        "blocked" => Ok(VerificationStatus::Blocked),
        "failed" => Ok(VerificationStatus::Failed),
        _ => Err(invalid("unknown verification status in context store")),
    }
}

fn update_kind_name(kind: ContextUpdateKind) -> &'static str {
    match kind {
        ContextUpdateKind::Brief => "brief",
        ContextUpdateKind::Entry => "entry",
        ContextUpdateKind::Handoff => "handoff",
        ContextUpdateKind::Ownership => "ownership",
    }
}

fn parse_update_kind(kind: &str) -> Result<ContextUpdateKind> {
    match kind {
        "brief" => Ok(ContextUpdateKind::Brief),
        "entry" => Ok(ContextUpdateKind::Entry),
        "handoff" => Ok(ContextUpdateKind::Handoff),
        "ownership" => Ok(ContextUpdateKind::Ownership),
        _ => Err(invalid("unknown update kind in context store")),
    }
}

pub fn update_json(update: &ContextUpdated) -> serde_json::Value {
    json!({
        "type": "context_updated",
        "sequence": update.sequence,
        "scope": update.scope.to_string(),
        "kind": update.kind,
        "key": update.key,
        "worker": update.worker,
        "updated_at": update.updated_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_core::{OrchestrationRunId, ProjectId};

    fn scope() -> ContextScope {
        ContextScope::Run(OrchestrationRunId::from_u128(42))
    }

    fn store() -> (tempfile::TempDir, ContextStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = ContextStore::open(dir.path()).unwrap();
        (dir, store)
    }

    #[cfg(unix)]
    #[test]
    fn database_is_private_to_the_owner() {
        use std::os::unix::fs::PermissionsExt;

        let (dir, _store) = store();
        let permissions = std::fs::metadata(dir.path().join("context.sqlite3"))
            .unwrap()
            .permissions();
        assert_eq!(permissions.mode() & 0o777, 0o600);
    }

    #[test]
    fn brief_previews_are_bounded_and_backfilled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("context.sqlite3");
        {
            let connection = rusqlite::Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE briefs (
                        scope TEXT PRIMARY KEY,
                        goal TEXT NOT NULL,
                        constraints_json TEXT NOT NULL,
                        verification_json TEXT NOT NULL,
                        updated_at INTEGER NOT NULL
                    ) STRICT, WITHOUT ROWID;
                    INSERT INTO briefs VALUES (
                        'run:00000000-0000-0000-0000-00000000002a',
                        'legacy goal',
                        '[\"legacy constraint\"]',
                        '[\"cargo test\"]',
                        0
                    );
                    PRAGMA user_version = 4;",
                )
                .unwrap();
        }
        let store = ContextStore::open_database(&path).unwrap();
        let preamble = store.render_preamble(scope(), 4096).unwrap();
        assert!(preamble.contains("Goal: legacy goal"), "{preamble}");
        assert!(preamble.contains("- legacy constraint"), "{preamble}");
        assert!(preamble.contains("- cargo test"), "{preamble}");
        assert_eq!(
            store.brief(scope()).unwrap().unwrap().constraints,
            vec!["legacy constraint".to_owned()]
        );
    }

    #[test]
    fn entry_previews_are_bounded_and_backfilled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("context.sqlite3");
        {
            let connection = rusqlite::Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE entries (
                        scope TEXT NOT NULL,
                        key TEXT NOT NULL,
                        value TEXT NOT NULL,
                        author_worker TEXT,
                        version INTEGER NOT NULL,
                        updated_at INTEGER NOT NULL,
                        PRIMARY KEY (scope, key)
                    ) STRICT, WITHOUT ROWID;
                    INSERT INTO entries VALUES ('run:00000000-0000-0000-0000-00000000002a', 'large', printf('%.200c', 'x'), 'worker-a', 1, 0);
                    PRAGMA user_version = 3;",
                )
                .unwrap();
        }
        let store = ContextStore::open_database(&path).unwrap();
        let previews = store
            .fold_entry_previews(scope(), Vec::new(), |mut previews, preview| {
                previews.push(preview);
                previews
            })
            .unwrap();
        assert_eq!(previews.len(), 1);
        assert_eq!(previews[0].value_preview.len(), 160);
        assert_eq!(
            store.entry(scope(), "large").unwrap().unwrap().value.len(),
            200
        );
    }

    #[test]
    fn entries_round_trip_and_version() {
        let (_dir, mut store) = store();
        let worker = WorkerLabel::new("worker-a");
        let first = store
            .set_entry(scope(), "contract", "v1", Some(&worker))
            .unwrap();
        assert_eq!(first.version, 1);
        let second = store
            .set_entry(scope(), "contract", "v2", Some(&worker))
            .unwrap();
        assert_eq!(second.version, 2);
        let loaded = store.entry(scope(), "contract").unwrap().unwrap();
        assert_eq!(loaded.value, "v2");
        assert_eq!(loaded.author_worker, Some(worker));
        assert_eq!(store.entries(scope()).unwrap().len(), 1);
    }

    #[test]
    fn brief_handoff_and_updates_round_trip() {
        let (_dir, mut store) = store();
        let brief = store
            .set_brief(
                scope(),
                "build blackboard",
                &["bounded context".to_owned()],
                &["cargo test".to_owned()],
            )
            .unwrap();
        assert_eq!(store.brief(scope()).unwrap().unwrap(), brief);
        let handoff = HandoffRecord {
            worker: WorkerLabel::new("worker-a"),
            summary: "store implemented".into(),
            changed_files: vec![PathBuf::from("crates/engine/src/context.rs")],
            branch: Some("branch".into()),
            verification_status: VerificationStatus::Ok,
            open_questions: vec!["ship it?".into()],
            updated_at: chrono::Utc::now(),
        };
        store.record_handoff(scope(), &handoff).unwrap();
        let loaded = store.handoffs(scope()).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].summary, handoff.summary);
        assert_eq!(loaded[0].changed_files, handoff.changed_files);
        let updates = store.updates_since(scope(), 0, 10).unwrap();
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0].kind, ContextUpdateKind::Brief);
        assert_eq!(updates[1].kind, ContextUpdateKind::Handoff);
    }

    #[test]
    fn merge_brief_preserves_unspecified_fields() {
        let (_dir, mut store) = store();
        store
            .set_brief(
                scope(),
                "first goal",
                &["constraint".to_owned()],
                &["verify".to_owned()],
            )
            .unwrap();
        let merged = store
            .merge_brief(scope(), "second goal", None, None)
            .unwrap();
        assert_eq!(merged.goal, "second goal");
        assert_eq!(merged.constraints, vec!["constraint"]);
        assert_eq!(merged.verification_commands, vec!["verify"]);
        let preamble = store.render_preamble(scope(), 4096).unwrap();
        assert!(preamble.contains("Goal: second goal"), "{preamble}");
        assert!(preamble.contains("- constraint"), "{preamble}");
        assert!(preamble.contains("- verify"), "{preamble}");
    }

    #[test]
    fn preamble_is_bounded_and_omits_values() {
        let (_dir, mut store) = store();
        store
            .set_brief(
                scope(),
                "goal",
                &[format!("constraint-{}-tail", "x".repeat(8192))],
                &["verify".to_owned()],
            )
            .unwrap();
        store
            .set_entry(scope(), "secret-contract", "do-not-inject", None)
            .unwrap();
        let preamble = store.render_preamble(scope(), 240).unwrap();
        assert!(preamble.len() <= 240);
        assert!(preamble.contains("Goal: goal"));
        assert!(preamble.contains("- constraint-"), "{preamble}");
        assert!(!preamble.contains("-tail"), "{preamble}");
        assert!(!preamble.contains("- verify"), "{preamble}");
        assert!(!preamble.contains("do-not-inject"));
    }

    #[test]
    fn larger_preambles_decode_briefs_beyond_the_preview_budget() {
        let (_dir, mut store) = store();
        let constraint = "x".repeat(5000);
        store
            .set_brief(
                scope(),
                "goal",
                std::slice::from_ref(&constraint),
                &["verify".to_owned()],
            )
            .unwrap();
        let preamble = store.render_preamble(scope(), 8192).unwrap();
        assert!(preamble.contains(&constraint), "{preamble}");
        assert!(preamble.contains("- verify"), "{preamble}");
    }

    #[test]
    fn preamble_uses_bounded_single_line_handoff_previews() {
        let (_dir, mut store) = store();
        let handoff = HandoffRecord {
            worker: WorkerLabel::new("worker-a"),
            summary: format!("start\n{}tail", "x".repeat(200)),
            changed_files: vec![PathBuf::from("large-file-list-not-injected")],
            branch: None,
            verification_status: VerificationStatus::Blocked,
            open_questions: vec!["questions-not-injected".into()],
            updated_at: chrono::Utc::now(),
        };
        store.record_handoff(scope(), &handoff).unwrap();
        let preamble = store.render_preamble(scope(), 4096).unwrap();
        assert!(preamble.contains("worker-a [blocked]: start"), "{preamble}");
        assert!(!preamble.contains("tail"), "{preamble}");
        assert!(
            !preamble.contains("large-file-list-not-injected"),
            "{preamble}"
        );
        assert!(!preamble.contains("questions-not-injected"), "{preamble}");
        assert!(!preamble.lines().any(|line| line.len() > 220), "{preamble}");
    }

    #[test]
    fn preamble_uses_bounded_single_line_ownership_previews() {
        let (_dir, mut store) = store();
        let ownership = OwnershipRecord {
            worker: WorkerLabel::new("worker-a"),
            worktree_path: None,
            branch: None,
            owned_globs: vec![
                format!("first\n{}tail", "x".repeat(200)),
                "second-not-injected".into(),
            ],
            updated_at: chrono::Utc::now(),
        };
        store.set_ownership(scope(), &ownership).unwrap();
        let preamble = store.render_preamble(scope(), 4096).unwrap();
        assert!(preamble.contains("worker-a: first"), "{preamble}");
        assert!(!preamble.contains("tail"), "{preamble}");
        assert!(!preamble.contains("second-not-injected"), "{preamble}");
        assert!(!preamble.lines().any(|line| line.len() > 220), "{preamble}");
    }

    #[test]
    fn ownership_previews_preserve_consecutive_spaces() {
        let (_dir, mut store) = store();
        let ownership = OwnershipRecord {
            worker: WorkerLabel::new("worker-a"),
            worktree_path: None,
            branch: None,
            owned_globs: vec!["crates/foo  bar/**".into()],
            updated_at: chrono::Utc::now(),
        };
        store.set_ownership(scope(), &ownership).unwrap();
        let preamble = store.render_preamble(scope(), 4096).unwrap();
        assert!(
            preamble.contains("worker-a: crates/foo  bar/**"),
            "{preamble}"
        );
    }

    #[test]
    fn existing_ownership_is_migrated_for_preamble_previews() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("context.sqlite3");
        {
            let connection = Connection::open(&database).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE ownership (
                        scope TEXT NOT NULL,
                        worker TEXT NOT NULL,
                        worktree_path TEXT,
                        branch TEXT,
                        owned_globs_json TEXT NOT NULL,
                        updated_at INTEGER NOT NULL,
                        PRIMARY KEY (scope, worker)
                    ) STRICT, WITHOUT ROWID;",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO ownership(
                        scope, worker, worktree_path, branch, owned_globs_json, updated_at
                     ) VALUES (?1, 'legacy-owner', NULL, NULL, '[\"legacy-alpha\",\"legacy-beta\"]', 1)",
                    params![scope().storage_key()],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO ownership(
                        scope, worker, worktree_path, branch, owned_globs_json, updated_at
                     ) VALUES (?1, 'empty-owner', NULL, NULL, '[]', 1)",
                    params![scope().storage_key()],
                )
                .unwrap();
        }
        let store = ContextStore::open(dir.path()).unwrap();
        let preamble = store.render_preamble(scope(), 4096).unwrap();
        assert!(
            preamble.contains("legacy-owner: legacy-alpha, legacy-beta"),
            "{preamble}"
        );
        let ownership = store.ownership(scope()).unwrap();
        assert!(ownership.iter().any(|record| {
            record.worker.0.as_str() == "legacy-owner"
                && record.owned_globs == vec!["legacy-alpha", "legacy-beta"]
        }));
        assert!(ownership.iter().any(|record| {
            record.worker.0.as_str() == "empty-owner" && record.owned_globs.is_empty()
        }));
        let overlaps = store
            .ownership_overlaps(scope(), &["legacy-alpha".to_owned()], None)
            .unwrap();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(overlaps[0].worker, WorkerLabel::new("legacy-owner"));
    }

    #[test]
    fn inline_previews_replace_unicode_line_separators() {
        assert_eq!(
            inline_text("start\u{2028}middle\u{2029}end"),
            "start middle end"
        );
    }

    #[test]
    fn ownership_overlaps_detect_nested_claims_and_exclude_current_worker() {
        let (_dir, mut store) = store();
        for (worker, glob) in [
            ("worker-a", "crates/engine/**"),
            ("worker-b", "crates/core/**"),
        ] {
            store
                .set_ownership(
                    scope(),
                    &OwnershipRecord {
                        worker: WorkerLabel::new(worker),
                        worktree_path: None,
                        branch: None,
                        owned_globs: vec![glob.into()],
                        updated_at: chrono::Utc::now(),
                    },
                )
                .unwrap();
        }

        let requested = vec!["crates/engine/src/**".to_owned()];
        let overlaps = store.ownership_overlaps(scope(), &requested, None).unwrap();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(overlaps[0].worker, WorkerLabel::new("worker-a"));
        assert_eq!(overlaps[0].owned_glob, "crates/engine/**");
        let excluded = store
            .ownership_overlaps(scope(), &requested, Some(&WorkerLabel::new("worker-a")))
            .unwrap();
        assert!(excluded.is_empty());

        let broad = store
            .ownership_overlaps(scope(), &["**".to_owned()], None)
            .unwrap();
        assert_eq!(broad.len(), 2);
        assert!(
            store
                .ownership_overlaps(scope(), &["crates/other/**".to_owned()], None)
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .ownership_overlaps(scope(), &[String::new()], None)
                .is_err()
        );
    }

    #[test]
    fn ownership_edit_overlaps_match_changed_files_to_other_workers() {
        let (_dir, mut store) = store();
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worker: WorkerLabel::new("worker-a"),
                    worktree_path: None,
                    branch: None,
                    owned_globs: vec!["crates/engine/**".into()],
                    updated_at: chrono::Utc::now(),
                },
            )
            .unwrap();
        let files = vec![PathBuf::from("crates/engine/src/context.rs")];
        let overlaps = store
            .ownership_edit_overlaps(scope(), &files, Some(&WorkerLabel::new("worker-b")))
            .unwrap();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(overlaps[0].worker, WorkerLabel::new("worker-a"));
        assert_eq!(overlaps[0].owned_glob, "crates/engine/**");
        assert_eq!(overlaps[0].changed_file, "crates/engine/src/context.rs");
        assert!(
            store
                .ownership_edit_overlaps(scope(), &[PathBuf::from("crates/core/src/lib.rs")], None,)
                .unwrap()
                .is_empty()
        );

        let handoff = HandoffRecord {
            worker: WorkerLabel::new("worker-b"),
            summary: "edited engine".into(),
            changed_files: files,
            branch: None,
            verification_status: VerificationStatus::Ok,
            open_questions: vec![],
            updated_at: chrono::Utc::now(),
        };
        let overlaps = store
            .record_handoff_with_overlaps(scope(), &handoff)
            .unwrap();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(store.handoffs(scope()).unwrap().len(), 1);
    }

    #[test]
    fn ownership_edit_overlaps_resolve_parent_components_in_worktrees() {
        let (dir, mut store) = store();
        let worktree = dir.path().join("project");
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worker: WorkerLabel::new("worker-a"),
                    worktree_path: Some(worktree.join("nested/..")),
                    branch: None,
                    owned_globs: vec!["src/**".into()],
                    updated_at: chrono::Utc::now(),
                },
            )
            .unwrap();
        let absolute = worktree.join("src/lib.rs");
        assert_eq!(
            store
                .ownership_edit_overlaps(scope(), &[absolute], None)
                .unwrap()
                .len(),
            1
        );
    }

    #[cfg(unix)]
    #[test]
    fn ownership_edit_overlaps_resolve_symlinked_worktree_parents() {
        use std::os::unix::fs::symlink;

        let (dir, mut store) = store();
        let target = dir.path().join("target/project");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(dir.path().join("target/dir")).unwrap();
        symlink(dir.path().join("target/dir"), dir.path().join("link")).unwrap();
        let spelled_worktree = dir.path().join("link/../project");
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worker: WorkerLabel::new("worker-a"),
                    worktree_path: Some(spelled_worktree),
                    branch: None,
                    owned_globs: vec!["src/**".into()],
                    updated_at: chrono::Utc::now(),
                },
            )
            .unwrap();
        assert_eq!(
            store
                .ownership_edit_overlaps(scope(), &[target.join("src/lib.rs")], None)
                .unwrap()
                .len(),
            1
        );
        let lexical_parent_file = dir.path().join("project/src/lib.rs");
        assert!(
            store
                .ownership_edit_overlaps(scope(), &[lexical_parent_file], None)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn ownership_edit_overlaps_normalize_dot_globs_and_worktree_absolute_paths() {
        let (dir, mut store) = store();
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worker: WorkerLabel::new("worker-a"),
                    worktree_path: Some(dir.path().to_path_buf()),
                    branch: None,
                    owned_globs: vec!["./src/**".into()],
                    updated_at: chrono::Utc::now(),
                },
            )
            .unwrap();
        assert_eq!(
            store
                .ownership_edit_overlaps(scope(), &[PathBuf::from("src/lib.rs")], None)
                .unwrap()
                .len(),
            1
        );
        let absolute = dir.path().join("src/lib.rs");
        assert_eq!(
            store
                .ownership_edit_overlaps(scope(), &[absolute], None)
                .unwrap()
                .len(),
            1
        );
        let nested_absolute = dir.path().join("crates/engine/src/lib.rs");
        assert!(
            store
                .ownership_edit_overlaps(scope(), &[nested_absolute], None)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn ownership_overlap_prefixes_normalize_current_directory_components() {
        assert_eq!(
            ownership_literal_prefix("crates/./engine/**"),
            "crates/engine"
        );

        let (_dir, mut store) = store();
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worker: WorkerLabel::new("worker-a"),
                    worktree_path: None,
                    branch: None,
                    owned_globs: vec!["crates/./engine/**".into()],
                    updated_at: chrono::Utc::now(),
                },
            )
            .unwrap();
        let overlaps = store
            .ownership_overlaps(scope(), &["crates/engine/src/**".to_owned()], None)
            .unwrap();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(overlaps[0].owned_glob, "crates/./engine/**");
    }

    #[test]
    fn existing_handoffs_are_migrated_for_preamble_previews() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("context.sqlite3");
        {
            let connection = Connection::open(&database).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE handoffs (
                        scope TEXT NOT NULL,
                        worker TEXT NOT NULL,
                        summary TEXT NOT NULL,
                        changed_files_json TEXT NOT NULL,
                        branch TEXT,
                        verification_status TEXT NOT NULL,
                        open_questions_json TEXT NOT NULL,
                        updated_at INTEGER NOT NULL,
                        PRIMARY KEY (scope, worker)
                    ) STRICT, WITHOUT ROWID;",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO handoffs(
                        scope, worker, summary, changed_files_json, branch,
                        verification_status, open_questions_json, updated_at
                     ) VALUES (?1, 'legacy', 'legacy summary', '[]', NULL, 'ok', '[]', 1)",
                    params![scope().storage_key()],
                )
                .unwrap();
        }
        let store = ContextStore::open(dir.path()).unwrap();
        let preamble = store.render_preamble(scope(), 4096).unwrap();
        assert!(
            preamble.contains("legacy [ok]: legacy summary"),
            "{preamble}"
        );
        assert_eq!(
            store.handoffs(scope()).unwrap()[0].summary,
            "legacy summary"
        );
    }

    #[test]
    fn incomplete_handoff_preview_migration_is_repaired() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("context.sqlite3");
        {
            let connection = Connection::open(&database).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE handoffs (
                        scope TEXT NOT NULL,
                        worker TEXT NOT NULL,
                        summary TEXT NOT NULL,
                        summary_preview TEXT NOT NULL DEFAULT '',
                        changed_files_json TEXT NOT NULL,
                        branch TEXT,
                        verification_status TEXT NOT NULL,
                        open_questions_json TEXT NOT NULL,
                        updated_at INTEGER NOT NULL,
                        PRIMARY KEY (scope, worker)
                    ) STRICT, WITHOUT ROWID;",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO handoffs(
                        scope, worker, summary, summary_preview, changed_files_json, branch,
                        verification_status, open_questions_json, updated_at
                     ) VALUES (?1, 'legacy', 'repair me', '', '[]', NULL, 'ok', '[]', 1)",
                    params![scope().storage_key()],
                )
                .unwrap();
        }
        let store = ContextStore::open(dir.path()).unwrap();
        let preamble = store.render_preamble(scope(), 4096).unwrap();
        assert!(preamble.contains("legacy [ok]: repair me"), "{preamble}");
    }

    #[test]
    fn project_preamble_uses_project_scoped_lookup() {
        let (_dir, mut store) = store();
        let project = ProjectId::from_u128(4242);
        let scope = ContextScope::Project(project);
        store.set_entry(scope, "key", "value", None).unwrap();
        let preamble = store.render_preamble(scope, 4096).unwrap();
        assert!(
            preamble.contains(&format!(
                "hyperlattice context get <key> --project {project}"
            )),
            "{preamble}"
        );
    }

    #[test]
    fn scopes_are_isolated() {
        let (_dir, mut store) = store();
        let other = ContextScope::Run(OrchestrationRunId::from_u128(43));
        store.set_entry(scope(), "key", "one", None).unwrap();
        store.set_entry(other, "key", "two", None).unwrap();
        assert_eq!(store.entry(scope(), "key").unwrap().unwrap().value, "one");
        assert_eq!(store.entry(other, "key").unwrap().unwrap().value, "two");
        assert_eq!(store.updates_since(scope(), 0, 10).unwrap().len(), 1);
    }

    #[test]
    fn batched_entries_are_versioned_and_visible() {
        let (_dir, mut store) = store();
        let entries = vec![
            ("a".to_owned(), "one".to_owned()),
            ("b".to_owned(), "two".to_owned()),
        ];
        assert_eq!(store.set_entries(scope(), entries, None).unwrap(), 2);
        assert_eq!(store.entry(scope(), "a").unwrap().unwrap().value, "one");
        assert_eq!(store.updates_since(scope(), 0, 10).unwrap().len(), 2);
        let versions = store
            .fold_entry_keys(scope(), Vec::new(), |mut versions, key, version| {
                versions.push((key.to_owned(), version));
                versions
            })
            .unwrap();
        assert_eq!(versions, vec![("a".to_owned(), 1), ("b".to_owned(), 1)]);
    }

    #[test]
    fn ownership_round_trip() {
        let (_dir, mut store) = store();
        let ownership = OwnershipRecord {
            worker: WorkerLabel::new("worker-a"),
            worktree_path: Some(PathBuf::from("/tmp/worktree")),
            branch: Some("worker-a".into()),
            owned_globs: vec!["crates/engine/**".into()],
            updated_at: chrono::Utc::now(),
        };
        store.set_ownership(scope(), &ownership).unwrap();
        let loaded = store.ownership(scope()).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].worker, ownership.worker);
        assert_eq!(loaded[0].worktree_path, ownership.worktree_path);
        assert_eq!(loaded[0].owned_globs, ownership.owned_globs);
        assert_eq!(
            store.updates_since(scope(), 0, 10).unwrap()[0].kind,
            ContextUpdateKind::Ownership
        );
    }

    #[test]
    fn concurrent_writers_commit_all_entries() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_owned();
        let mut handles = Vec::new();
        for writer in 0..4 {
            let root = root.clone();
            handles.push(std::thread::spawn(move || {
                let mut store = ContextStore::open(&root).unwrap();
                let worker = WorkerLabel::new(format!("writer-{writer}"));
                for index in 0..50 {
                    store
                        .set_entry(
                            scope(),
                            &format!("writer-{writer}-{index}"),
                            "value",
                            Some(&worker),
                        )
                        .unwrap();
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        let store = ContextStore::open(&root).unwrap();
        assert_eq!(store.entries(scope()).unwrap().len(), 200);
        assert_eq!(store.latest_sequence(scope()).unwrap(), 200);
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_ownership_worktrees_are_rejected() {
        use std::os::unix::ffi::OsStringExt;

        let (_dir, mut store) = store();
        let ownership = OwnershipRecord {
            worker: WorkerLabel::new("worker-a"),
            worktree_path: Some(PathBuf::from(std::ffi::OsString::from_vec(vec![
                b'/', 0xff,
            ]))),
            branch: None,
            owned_globs: vec!["crates/**".into()],
            updated_at: chrono::Utc::now(),
        };
        assert!(store.set_ownership(scope(), &ownership).is_err());
        assert!(store.ownership(scope()).unwrap().is_empty());
    }

    #[test]
    fn invalid_keys_are_rejected() {
        let (_dir, mut store) = store();
        assert!(store.set_entry(scope(), "", "value", None).is_err());
        assert!(store.set_entry(scope(), "bad\nkey", "value", None).is_err());
    }
}

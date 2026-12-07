use hl_core::{
    ContextEntry, ContextScope, ContextUpdate, ContextUpdateKind, HandoffRecord, OwnershipRecord,
    RunBrief, SharedContext, SharedText, VerificationStatus, WorkerId, WorkerLabel,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::json;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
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
const BRIEF_PREAMBLE_PREVIEW_BYTES: usize = 16384;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct HandoffPreview {
    pub worker: WorkerId,
    pub label: WorkerLabel,
    pub verification_status: VerificationStatus,
    pub summary_preview: String,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ContextEntryPreview {
    pub key: String,
    pub value_preview: String,
    pub author_worker: Option<WorkerId>,
    pub version: u64,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OwnershipOverlap {
    pub worker: WorkerId,
    pub label: WorkerLabel,
    pub owned_glob: String,
    pub requested_glob: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OwnershipEditOverlap {
    pub worker: WorkerId,
    pub label: WorkerLabel,
    pub owned_glob: String,
    pub changed_file: String,
}

fn deterministic_worker_id(label: &WorkerLabel) -> WorkerId {
    WorkerId(uuid::Uuid::new_v5(
        &uuid::Uuid::NAMESPACE_URL,
        format!("hyperlattice-worker:{label}").as_bytes(),
    ))
}

fn shared_text(value: &str) -> SharedText {
    Arc::from(value)
}

fn shared_texts(values: &[String]) -> Vec<SharedText> {
    values.iter().map(|value| shared_text(value)).collect()
}

fn parse_worker_id(value: String) -> Result<WorkerId> {
    value
        .parse()
        .map_err(|error| invalid(format!("invalid worker id in context store: {error}")))
}

fn parse_optional_worker_id(value: Option<String>) -> Result<Option<WorkerId>> {
    value.map(parse_worker_id).transpose()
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
                preamble_preview TEXT NOT NULL DEFAULT '',
                updated_at INTEGER NOT NULL
            ) STRICT, WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS brief_items (
                scope TEXT NOT NULL,
                kind TEXT NOT NULL,
                item_index INTEGER NOT NULL,
                value TEXT NOT NULL,
                PRIMARY KEY (scope, kind, item_index)
            ) STRICT;
            CREATE TABLE IF NOT EXISTS brief_item_previews (
                scope TEXT NOT NULL,
                kind TEXT NOT NULL,
                item_index INTEGER NOT NULL,
                value_preview TEXT NOT NULL,
                PRIMARY KEY (scope, kind, item_index)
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
                worker_label TEXT NOT NULL,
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
                worker_label TEXT NOT NULL,
                worktree_path TEXT NOT NULL,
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
                required_literal TEXT NOT NULL DEFAULT '',
                worktree_path TEXT NOT NULL DEFAULT '',
                PRIMARY KEY (scope, root_component, worker, glob_index)
            ) STRICT, WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS ownership_glob_values (
                scope TEXT NOT NULL,
                worker TEXT NOT NULL,
                glob_index INTEGER NOT NULL,
                owned_glob TEXT NOT NULL,
                PRIMARY KEY (scope, worker, glob_index)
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
                ON handoffs(scope, updated_at DESC, worker, worker_label, verification_status, summary_preview);
            CREATE INDEX IF NOT EXISTS ownership_scope_preamble
                ON ownership(scope, worker, worker_label, owned_globs_preview);",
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
        let preamble_preview = brief_preamble_preview(goal, constraints, verification_commands);
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO briefs(scope, goal, preamble_preview, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(scope) DO UPDATE SET
                goal = excluded.goal,
                preamble_preview = excluded.preamble_preview,
                updated_at = excluded.updated_at",
            params![scope_key, goal, preamble_preview, now],
        )?;
        replace_brief_items(&transaction, &scope_key, "constraint", constraints)?;
        replace_brief_items(
            &transaction,
            &scope_key,
            "verification",
            verification_commands,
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
            goal: shared_text(goal),
            constraints: shared_texts(constraints),
            verification_commands: shared_texts(verification_commands),
            updated_at: Some(time(now)),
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
        let transaction = self.connection.transaction()?;
        merge_brief_row(&transaction, &scope_key, goal, now)?;
        if let Some(constraints) = constraints {
            replace_brief_items(&transaction, &scope_key, "constraint", constraints)?;
        }
        if let Some(verification_commands) = verification_commands {
            replace_brief_items(
                &transaction,
                &scope_key,
                "verification",
                verification_commands,
            )?;
        }
        insert_event(
            &transaction,
            &scope_key,
            ContextUpdateKind::Brief,
            None,
            None,
            now,
        )?;
        let constraints = brief_item_values(&transaction, &scope_key, "constraint")?;
        let verification_commands = brief_item_values(&transaction, &scope_key, "verification")?;
        let preamble_preview = brief_preamble_preview(goal, &constraints, &verification_commands);
        transaction.execute(
            "UPDATE briefs SET preamble_preview = ?2 WHERE scope = ?1",
            params![scope_key, preamble_preview],
        )?;
        transaction.commit()?;
        Ok(RunBrief {
            goal: shared_text(goal),
            constraints: shared_texts(&constraints),
            verification_commands: shared_texts(&verification_commands),
            updated_at: Some(time(now)),
        })
    }

    /// Merges a brief without materializing unchanged constraint or verification values.
    pub fn merge_brief_compact(
        &mut self,
        scope: ContextScope,
        goal: &str,
        constraints: Option<&[String]>,
        verification_commands: Option<&[String]>,
    ) -> Result<()> {
        if goal.trim().is_empty() {
            return Err(invalid("brief goal cannot be empty"));
        }
        let scope_key = scope.storage_key();
        let now = now_ms();
        let transaction = self.connection.transaction()?;
        merge_brief_row(&transaction, &scope_key, goal, now)?;
        if let Some(constraints) = constraints {
            replace_brief_items(&transaction, &scope_key, "constraint", constraints)?;
        }
        if let Some(verification_commands) = verification_commands {
            replace_brief_items(
                &transaction,
                &scope_key,
                "verification",
                verification_commands,
            )?;
        }
        insert_event(
            &transaction,
            &scope_key,
            ContextUpdateKind::Brief,
            None,
            None,
            now,
        )?;
        let preamble_preview = merged_brief_preamble_preview(
            &transaction,
            &scope_key,
            goal,
            constraints,
            verification_commands,
        )?;
        transaction.execute(
            "UPDATE briefs SET preamble_preview = ?2 WHERE scope = ?1",
            params![scope_key, preamble_preview],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn brief(&self, scope: ContextScope) -> Result<Option<RunBrief>> {
        let scope_key = scope.storage_key();
        let Some((goal, updated_at)) = self
            .connection
            .prepare_cached("SELECT goal, updated_at FROM briefs WHERE scope = ?1")?
            .query_row(params![scope_key], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .optional()?
        else {
            return Ok(None);
        };
        let constraints = brief_item_values(&self.connection, &scope_key, "constraint")?;
        let verification_commands =
            brief_item_values(&self.connection, &scope_key, "verification")?;
        Ok(Some(RunBrief {
            goal: shared_text(&goal),
            constraints: shared_texts(&constraints),
            verification_commands: shared_texts(&verification_commands),
            updated_at: Some(time(updated_at)),
        }))
    }

    pub fn set_entry(
        &mut self,
        scope: ContextScope,
        key: &str,
        value: &str,
        author_worker: Option<&WorkerId>,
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
            key: shared_text(key),
            value: shared_text(value),
            author_worker: author_worker.copied(),
            version,
            updated_at: time(now),
        })
    }

    pub fn set_entries(
        &mut self,
        scope: ContextScope,
        entries: impl IntoIterator<Item = (String, String)>,
        author_worker: Option<&WorkerId>,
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
             FROM entries INDEXED BY entries_scope_preview WHERE scope = ?1 ORDER BY key",
        )?;
        let mut rows = statement.query(params![scope.storage_key()])?;
        let mut acc = init;
        while let Some(row) = rows.next()? {
            acc = fold(
                acc,
                ContextEntryPreview {
                    key: row.get(0)?,
                    value_preview: row.get(1)?,
                    author_worker: row
                        .get::<_, Option<String>>(2)?
                        .map(parse_worker_id)
                        .transpose()?,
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

    pub fn record_handoff(
        &mut self,
        scope: ContextScope,
        handoff: &HandoffRecord,
        worker_label: &WorkerLabel,
    ) -> Result<()> {
        self.record_handoff_with_overlaps(scope, handoff, worker_label)
            .map(|_| ())
    }

    pub fn record_handoff_with_overlaps(
        &mut self,
        scope: ContextScope,
        handoff: &HandoffRecord,
        worker_label: &WorkerLabel,
    ) -> Result<Vec<OwnershipEditOverlap>> {
        let mut overlaps = self.record_handoff_with_overlap_fold(
            scope,
            handoff,
            worker_label,
            Vec::new(),
            |mut overlaps, overlap| {
                overlaps.push(overlap);
                overlaps
            },
        )?;
        overlaps.sort_by(|first, second| {
            (&first.worker.0, &first.owned_glob, &first.changed_file).cmp(&(
                &second.worker.0,
                &second.owned_glob,
                &second.changed_file,
            ))
        });
        Ok(overlaps)
    }

    /// Folds edit overlaps inside the handoff write transaction; keep the callback fast and nonblocking.
    pub fn record_handoff_with_overlap_fold<T>(
        &mut self,
        scope: ContextScope,
        handoff: &HandoffRecord,
        worker_label: &WorkerLabel,
        init: T,
        fold: impl FnMut(T, OwnershipEditOverlap) -> T,
    ) -> Result<T> {
        if handoff.worker.0.is_nil() {
            return Err(invalid("handoff worker cannot be the nil UUID"));
        }
        if worker_label.0.trim().is_empty() {
            return Err(invalid("handoff worker label cannot be empty"));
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
        let overlaps = fold_ownership_edit_overlaps_in(
            &transaction,
            scope,
            &handoff.changed_files,
            None,
            Some(&handoff.worker),
            init,
            fold,
        )?;
        transaction.execute(
            "INSERT INTO handoffs(
                scope, worker, worker_label, summary, summary_preview, changed_files_json, branch,
                verification_status, open_questions_json, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(scope, worker) DO UPDATE SET
                worker_label = excluded.worker_label,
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
                worker_label.to_string(),
                handoff.summary.as_ref(),
                summary_preview,
                changed_files_json,
                handoff.branch.as_deref(),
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
            let open_questions: Vec<String> = serde_json::from_str(&questions)?;
            Ok(HandoffRecord {
                worker: parse_worker_id(worker)?,
                summary: shared_text(&summary),
                changed_files: serde_json::from_str(&files)?,
                branch: branch.map(|branch| shared_text(&branch)),
                verification_status: parse_status(&status)?,
                open_questions: shared_texts(&open_questions),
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
                    worker: parse_worker_id(worker)?,
                    summary: shared_text(&summary),
                    changed_files: serde_json::from_str(&files)?,
                    branch: branch.map(|branch| shared_text(&branch)),
                    verification_status: parse_status(&status)?,
                    open_questions: shared_texts(&serde_json::from_str::<Vec<String>>(&questions)?),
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
        let mut overlaps = self.claim_ownership_with_overlap_fold(
            scope,
            ownership,
            Vec::new(),
            |mut overlaps, overlap| {
                overlaps.push(overlap);
                overlaps
            },
        )?;
        overlaps.sort_by(|first, second| {
            (&first.worker.0, &first.owned_glob, &first.requested_glob).cmp(&(
                &second.worker.0,
                &second.owned_glob,
                &second.requested_glob,
            ))
        });
        Ok(overlaps)
    }

    /// Folds overlaps inside the ownership write transaction; keep the callback fast and nonblocking.
    pub fn claim_ownership_with_overlap_fold<T>(
        &mut self,
        scope: ContextScope,
        ownership: &OwnershipRecord,
        init: T,
        fold: impl FnMut(T, OwnershipOverlap) -> T,
    ) -> Result<T> {
        if ownership.worker.0.is_nil() {
            return Err(invalid("ownership worker cannot be the nil UUID"));
        }
        if ownership.label.0.trim().is_empty() {
            return Err(invalid("ownership worker label cannot be empty"));
        }
        let scope_key = scope.storage_key();
        let now = now_ms();
        for glob in &ownership.globs {
            if glob.trim().is_empty() {
                return Err(invalid("ownership glob cannot be empty"));
            }
            if globset::Glob::new(glob).is_err() {
                return Err(invalid("ownership glob is invalid"));
            }
        }
        let mut seen_globs = std::collections::HashSet::new();
        let globs = ownership
            .globs
            .iter()
            .filter(|glob| seen_globs.insert(glob.to_string()))
            .cloned()
            .collect::<Vec<_>>();
        let globs_json = serde_json::to_string(&globs)?;
        let globs_preview = inline_preview(
            &globs
                .iter()
                .map(|glob| glob.as_ref())
                .collect::<Vec<_>>()
                .join(", "),
        );
        let worktree_path = ownership.worktree.clone();
        let worktree_path = if worktree_path.is_absolute() {
            worktree_path.clone()
        } else {
            std::env::current_dir()?.join(worktree_path)
        };
        let worktree_path = canonicalize_worktree_path(&worktree_path);
        let worktree_path = worktree_path
            .to_str()
            .ok_or_else(|| invalid("ownership worktree path must be valid UTF-8"))?;
        let worker = ownership.worker.to_string();
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let requested_globs = globs
            .iter()
            .map(|glob| glob.to_string())
            .collect::<Vec<_>>();
        let overlaps = fold_ownership_overlaps_in(
            &transaction,
            scope,
            &requested_globs,
            Some(&ownership.worker),
            init,
            fold,
        )?;
        transaction.execute(
            "INSERT INTO ownership(
                scope, worker, worker_label, worktree_path, branch, owned_globs_json,
                owned_globs_preview, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(scope, worker) DO UPDATE SET
                worker_label = excluded.worker_label,
                worktree_path = excluded.worktree_path,
                branch = excluded.branch,
                owned_globs_json = excluded.owned_globs_json,
                owned_globs_preview = excluded.owned_globs_preview,
                updated_at = excluded.updated_at",
            params![
                scope_key,
                worker,
                ownership.label.to_string(),
                worktree_path,
                ownership.branch.as_deref(),
                globs_json,
                globs_preview,
                now
            ],
        )?;
        transaction.execute(
            "DELETE FROM ownership_glob_index WHERE scope = ?1 AND worker = ?2",
            params![scope_key, worker],
        )?;
        transaction.execute(
            "DELETE FROM ownership_glob_values WHERE scope = ?1 AND worker = ?2",
            params![scope_key, worker],
        )?;
        insert_ownership_index_rows(
            &transaction,
            &scope_key,
            &worker,
            worktree_path,
            &requested_globs,
        )?;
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
            "SELECT worker, worker_label, worktree_path, branch, owned_globs_json
             FROM ownership WHERE scope = ?1 ORDER BY worker",
        )?;
        let rows = statement.query_map(params![scope.storage_key()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?;
        rows.map(|row| {
            let (worker, label, worktree, branch, globs) = row?;
            let globs: Vec<String> = serde_json::from_str(&globs)?;
            Ok(OwnershipRecord {
                worker: parse_worker_id(worker)?,
                label: WorkerLabel::new(label),
                worktree: PathBuf::from(worktree),
                branch: branch.map(|branch| shared_text(&branch)),
                globs: shared_texts(&globs),
            })
        })
        .collect()
    }

    pub fn ownership_workers_for_label(
        &self,
        scope: ContextScope,
        label: &WorkerLabel,
    ) -> Result<Vec<WorkerId>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT worker FROM ownership INDEXED BY ownership_scope_preamble
             WHERE scope = ?1 AND worker_label = ?2 ORDER BY worker",
        )?;
        let rows = statement.query_map(params![scope.storage_key(), label.to_string()], |row| {
            row.get::<_, String>(0)
        })?;
        rows.map(|row| parse_worker_id(row?)).collect()
    }

    pub fn fold_ownership<T>(
        &self,
        scope: ContextScope,
        init: T,
        mut fold: impl FnMut(T, OwnershipRecord) -> T,
    ) -> Result<T> {
        let mut statement = self.connection.prepare_cached(
            "SELECT worker, worker_label, worktree_path, branch, owned_globs_json
             FROM ownership WHERE scope = ?1 ORDER BY worker",
        )?;
        let mut rows = statement.query(params![scope.storage_key()])?;
        let mut acc = init;
        while let Some(row) = rows.next()? {
            let worker: String = row.get(0)?;
            let label: String = row.get(1)?;
            let worktree: String = row.get(2)?;
            let branch: Option<String> = row.get(3)?;
            let globs: String = row.get(4)?;
            let globs: Vec<String> = serde_json::from_str(&globs)?;
            acc = fold(
                acc,
                OwnershipRecord {
                    worker: parse_worker_id(worker)?,
                    label: WorkerLabel::new(label),
                    worktree: PathBuf::from(worktree),
                    branch: branch.map(|branch| shared_text(&branch)),
                    globs: shared_texts(&globs),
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
        exclude_worker: Option<&WorkerId>,
    ) -> Result<Vec<OwnershipOverlap>> {
        collect_ownership_overlaps_in(&self.connection, scope, requested_globs, exclude_worker)
    }

    pub fn fold_ownership_overlaps<T>(
        &self,
        scope: ContextScope,
        requested_globs: &[String],
        exclude_worker: Option<&WorkerId>,
        init: T,
        fold: impl FnMut(T, OwnershipOverlap) -> T,
    ) -> Result<T> {
        fold_ownership_overlaps_in(
            &self.connection,
            scope,
            requested_globs,
            exclude_worker,
            init,
            fold,
        )
    }

    pub fn fold_ownership_edit_overlaps<T>(
        &self,
        scope: ContextScope,
        changed_files: &[PathBuf],
        exclude_worker: Option<&WorkerId>,
        init: T,
        fold: impl FnMut(T, OwnershipEditOverlap) -> T,
    ) -> Result<T> {
        fold_ownership_edit_overlaps_in(
            &self.connection,
            scope,
            changed_files,
            None,
            exclude_worker,
            init,
            fold,
        )
    }

    pub fn fold_ownership_edit_overlaps_with_worktree<T>(
        &self,
        scope: ContextScope,
        changed_files: &[PathBuf],
        worktree_root: &Path,
        exclude_worker: Option<&WorkerId>,
        init: T,
        fold: impl FnMut(T, OwnershipEditOverlap) -> T,
    ) -> Result<T> {
        fold_ownership_edit_overlaps_in(
            &self.connection,
            scope,
            changed_files,
            Some(worktree_root),
            exclude_worker,
            init,
            fold,
        )
    }

    pub fn ownership_edit_overlaps(
        &self,
        scope: ContextScope,
        changed_files: &[PathBuf],
        exclude_worker: Option<&WorkerId>,
    ) -> Result<Vec<OwnershipEditOverlap>> {
        collect_ownership_edit_overlaps_in(
            &self.connection,
            scope,
            changed_files,
            None,
            exclude_worker,
        )
    }

    pub fn ownership_edit_overlaps_with_worktree(
        &self,
        scope: ContextScope,
        changed_files: &[PathBuf],
        worktree_root: &Path,
        exclude_worker: Option<&WorkerId>,
    ) -> Result<Vec<OwnershipEditOverlap>> {
        collect_ownership_edit_overlaps_in(
            &self.connection,
            scope,
            changed_files,
            Some(worktree_root),
            exclude_worker,
        )
    }

    pub fn shared_context(&self, scope: ContextScope) -> Result<SharedContext> {
        let (run, project) = match scope {
            ContextScope::Run(run) => (Some(run), None),
            ContextScope::Project(project) => (None, Some(project)),
        };
        Ok(SharedContext {
            run,
            project,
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
    ) -> Result<Vec<ContextUpdate>> {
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
            Ok(ContextUpdate {
                sequence: sequence as u64,
                scope,
                kind: parse_update_kind(&kind)?,
                subject: key.map(|key| shared_text(&key)),
                worker: parse_optional_worker_id(worker)?,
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
            "SELECT worker, worker_label, verification_status, summary_preview, updated_at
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
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?;
        rows.map(|row| {
            let (worker, label, status, summary, updated_at) = row?;
            Ok(HandoffPreview {
                worker: parse_worker_id(worker)?,
                label: WorkerLabel::new(label),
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
        } else if let Some(goal) = self
            .connection
            .prepare_cached("SELECT goal FROM briefs WHERE scope = ?1")?
            .query_row(params![scope.storage_key()], |row| row.get::<_, String>(0))
            .optional()?
        {
            push_bounded(&mut output, "Goal: ", max_bytes);
            push_bounded(&mut output, &goal, max_bytes);
            push_bounded(&mut output, "\n", max_bytes);
            push_streamed_brief_section(
                &self.connection,
                &scope.storage_key(),
                "constraint",
                &mut output,
                "Constraints:\n",
                max_bytes,
            )?;
            push_streamed_brief_section(
                &self.connection,
                &scope.storage_key(),
                "verification",
                &mut output,
                "Verification commands:\n",
                max_bytes,
            )?;
        }
        let mut ownership_statement = self.connection.prepare_cached(
            "SELECT worker_label, owned_globs_preview FROM ownership WHERE scope = ?1 ORDER BY worker",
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
                        handoff.label,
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

fn brief_item_preview(value: &str) -> String {
    cap_utf8(value, BRIEF_PREAMBLE_PREVIEW_BYTES + 1).to_owned()
}

fn replace_brief_items(
    connection: &Connection,
    scope_key: &str,
    kind: &str,
    values: &[String],
) -> Result<()> {
    connection.execute(
        "DELETE FROM brief_items WHERE scope = ?1 AND kind = ?2",
        params![scope_key, kind],
    )?;
    connection.execute(
        "DELETE FROM brief_item_previews WHERE scope = ?1 AND kind = ?2",
        params![scope_key, kind],
    )?;
    let mut insert = connection.prepare_cached(
        "INSERT INTO brief_items(scope, kind, item_index, value)
         VALUES (?1, ?2, ?3, ?4)",
    )?;
    let mut insert_preview = connection.prepare_cached(
        "INSERT INTO brief_item_previews(scope, kind, item_index, value_preview)
         VALUES (?1, ?2, ?3, ?4)",
    )?;
    for (index, value) in values.iter().enumerate() {
        let index = index as i64;
        insert.execute(params![scope_key, kind, index, value])?;
        insert_preview.execute(params![scope_key, kind, index, brief_item_preview(value)])?;
    }
    Ok(())
}

fn brief_item_values(connection: &Connection, scope_key: &str, kind: &str) -> Result<Vec<String>> {
    let mut statement = connection.prepare_cached(
        "SELECT value FROM brief_items
         WHERE scope = ?1 AND kind = ?2 ORDER BY item_index",
    )?;
    let rows = statement.query_map(params![scope_key, kind], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

fn merge_brief_row(connection: &Connection, scope_key: &str, goal: &str, now: i64) -> Result<()> {
    connection.execute(
        "INSERT INTO briefs(scope, goal, updated_at)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(scope) DO UPDATE SET
            goal = excluded.goal,
            updated_at = excluded.updated_at",
        params![scope_key, goal, now],
    )?;
    Ok(())
}

fn push_brief_section_values<S: AsRef<str>>(
    output: &mut String,
    heading: &str,
    values: &[S],
    max_bytes: usize,
) {
    let mut first = true;
    for value in values {
        if first {
            push_bounded(output, heading, max_bytes);
            first = false;
        }
        push_bounded(output, "- ", max_bytes);
        push_bounded(output, value.as_ref(), max_bytes);
        push_bounded(output, "\n", max_bytes);
        if output.len() >= max_bytes {
            break;
        }
    }
}

fn utf8_prefix(bytes: &[u8]) -> Result<&str> {
    match std::str::from_utf8(bytes) {
        Ok(text) => Ok(text),
        Err(error) if error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()])
                .map_err(|_| invalid("invalid UTF-8 in brief item"))
        }
        Err(_) => Err(invalid("invalid UTF-8 in brief item")),
    }
}

fn push_bounded_prefix(output: &mut String, text: &str, max_bytes: usize, truncated: bool) {
    let remaining = max_bytes.saturating_sub(output.len());
    if text.len() <= remaining {
        output.push_str(text);
    } else {
        let mut end = remaining;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        output.push_str(&text[..end]);
    }
    if truncated && output.len() < max_bytes && !output.ends_with('\n') {
        output.push('\n');
    }
}

fn push_streamed_brief_section(
    connection: &Connection,
    scope_key: &str,
    kind: &str,
    output: &mut String,
    heading: &str,
    max_bytes: usize,
) -> Result<()> {
    let mut statement = connection.prepare_cached(
        "SELECT rowid FROM brief_items
         WHERE scope = ?1 AND kind = ?2 ORDER BY item_index",
    )?;
    let mut rows = statement.query(params![scope_key, kind])?;
    let mut first = true;
    while let Some(row) = rows.next()? {
        let rowid = row.get::<_, i64>(0)?;
        if first {
            push_bounded(output, heading, max_bytes);
            first = false;
        }
        push_bounded(output, "- ", max_bytes);
        let remaining = max_bytes.saturating_sub(output.len());
        if remaining > 0 {
            let blob = connection.blob_open("main", "brief_items", "value", rowid, true)?;
            let bytes_to_read = remaining.min(blob.len());
            let truncated = blob.len() > bytes_to_read;
            let mut bytes = vec![0_u8; bytes_to_read];
            blob.read_at_exact(&mut bytes, 0)?;
            let value = utf8_prefix(&bytes)?;
            push_bounded_prefix(output, value, max_bytes, truncated);
        }
        push_bounded(output, "\n", max_bytes);
        if output.len() >= max_bytes {
            break;
        }
    }
    Ok(())
}

fn push_stored_brief_section(
    connection: &Connection,
    scope_key: &str,
    kind: &str,
    output: &mut String,
    heading: &str,
    max_bytes: usize,
) -> Result<()> {
    let mut statement = connection.prepare_cached(
        "SELECT value_preview FROM brief_item_previews
         WHERE scope = ?1 AND kind = ?2 ORDER BY item_index",
    )?;
    let mut rows = statement.query(params![scope_key, kind])?;
    let mut first = true;
    while let Some(row) = rows.next()? {
        let value = row.get_ref(0)?.as_str()?;
        if first {
            push_bounded(output, heading, max_bytes);
            first = false;
        }
        push_bounded(output, "- ", max_bytes);
        push_bounded(output, value, max_bytes);
        push_bounded(output, "\n", max_bytes);
        if output.len() >= max_bytes {
            break;
        }
    }
    Ok(())
}

fn merged_brief_preamble_preview(
    connection: &Connection,
    scope_key: &str,
    goal: &str,
    constraints: Option<&[String]>,
    verification_commands: Option<&[String]>,
) -> Result<String> {
    let mut output = String::new();
    let max_bytes = BRIEF_PREAMBLE_PREVIEW_BYTES;
    push_bounded(&mut output, "Goal: ", max_bytes);
    push_bounded(&mut output, goal, max_bytes);
    push_bounded(&mut output, "\n", max_bytes);
    if let Some(constraints) = constraints {
        push_brief_section_values(&mut output, "Constraints:\n", constraints, max_bytes);
    } else {
        push_stored_brief_section(
            connection,
            scope_key,
            "constraint",
            &mut output,
            "Constraints:\n",
            max_bytes,
        )?;
    }
    if let Some(verification_commands) = verification_commands {
        push_brief_section_values(
            &mut output,
            "Verification commands:\n",
            verification_commands,
            max_bytes,
        );
    } else {
        push_stored_brief_section(
            connection,
            scope_key,
            "verification",
            &mut output,
            "Verification commands:\n",
            max_bytes,
        )?;
    }
    Ok(output)
}

fn brief_preamble_preview<S: AsRef<str>>(
    goal: &str,
    constraints: &[S],
    verification_commands: &[S],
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

fn push_brief_preamble<S: AsRef<str>>(
    output: &mut String,
    goal: &str,
    constraints: &[S],
    verification_commands: &[S],
    max_bytes: usize,
) {
    push_bounded(output, "Goal: ", max_bytes);
    push_bounded(output, goal, max_bytes);
    push_bounded(output, "\n", max_bytes);
    if !constraints.is_empty() {
        push_bounded(output, "Constraints:\n", max_bytes);
        for constraint in constraints {
            push_bounded(output, "- ", max_bytes);
            push_bounded(output, constraint.as_ref(), max_bytes);
            push_bounded(output, "\n", max_bytes);
        }
    }
    if !verification_commands.is_empty() {
        push_bounded(output, "Verification commands:\n", max_bytes);
        for command in verification_commands {
            push_bounded(output, "- ", max_bytes);
            push_bounded(output, command.as_ref(), max_bytes);
            push_bounded(output, "\n", max_bytes);
        }
    }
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

fn collect_ownership_overlaps_in(
    connection: &Connection,
    scope: ContextScope,
    requested_globs: &[String],
    exclude_worker: Option<&WorkerId>,
) -> Result<Vec<OwnershipOverlap>> {
    let mut overlaps = fold_ownership_overlaps_in(
        connection,
        scope,
        requested_globs,
        exclude_worker,
        Vec::new(),
        |mut overlaps, overlap| {
            overlaps.push(overlap);
            overlaps
        },
    )?;
    overlaps.sort_by(|first, second| {
        (&first.worker.0, &first.owned_glob, &first.requested_glob).cmp(&(
            &second.worker.0,
            &second.owned_glob,
            &second.requested_glob,
        ))
    });
    Ok(overlaps)
}

fn shared_literal_filter_prefix(prefixes: &[&str]) -> String {
    let Some(first) = prefixes.first() else {
        return String::new();
    };
    let mut shared = (*first).to_owned();
    for prefix in prefixes.iter().skip(1) {
        let mut shared_len = shared
            .bytes()
            .zip(prefix.bytes())
            .take_while(|(first, second)| first == second)
            .count();
        while !shared.is_char_boundary(shared_len) {
            shared_len -= 1;
        }
        shared.truncate(shared_len);
    }
    if prefixes.len() > 1 && prefixes.iter().any(|prefix| *prefix != *first) {
        if let Some(last_separator) = shared.rfind('/') {
            shared.truncate(last_separator);
        } else {
            shared.clear();
        }
    }
    shared
}

fn fold_ownership_overlaps_in<T>(
    connection: &Connection,
    scope: ContextScope,
    requested_globs: &[String],
    exclude_worker: Option<&WorkerId>,
    init: T,
    mut fold: impl FnMut(T, OwnershipOverlap) -> T,
) -> Result<T> {
    let scope_key = scope.storage_key();
    let mut unique_requested = Vec::with_capacity(requested_globs.len());
    let mut seen_requested = std::collections::HashSet::new();
    for requested_glob in requested_globs {
        if requested_glob.trim().is_empty() {
            return Err(invalid("ownership glob cannot be empty"));
        }
        if seen_requested.insert(requested_glob.as_str()) {
            unique_requested.push(requested_glob);
        }
    }
    let mut candidates = connection.prepare_cached(
        "SELECT candidates.worker, ownership.worker_label,
                glob_values.owned_glob, candidates.literal_prefix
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
         ) candidates
         JOIN ownership ON ownership.scope = ?1 AND ownership.worker = candidates.worker
         JOIN ownership_glob_values glob_values
            ON glob_values.scope = ?1
            AND glob_values.worker = candidates.worker
            AND glob_values.glob_index = candidates.glob_index
         WHERE ?3 = ''
            OR candidates.literal_prefix = ''
            OR candidates.literal_prefix = ?3
            OR substr(?3, 1, length(candidates.literal_prefix) + 1) = candidates.literal_prefix || '/'
            OR substr(candidates.literal_prefix, 1, length(?3) + 1) = ?3 || '/'
",
    )?;
    let mut grouped = std::collections::BTreeMap::<String, Vec<(&String, String)>>::new();
    for requested_glob in unique_requested {
        let requested_prefix = ownership_literal_prefix(requested_glob);
        let requested_root = ownership_root_component(&requested_prefix).to_owned();
        grouped
            .entry(requested_root)
            .or_default()
            .push((requested_glob, requested_prefix));
    }
    let mut acc = init;
    for (requested_root, requested) in grouped {
        let prefixes = requested
            .iter()
            .map(|(_, prefix)| prefix.as_str())
            .collect::<Vec<_>>();
        let filter_prefix = shared_literal_filter_prefix(&prefixes);
        let mut rows = candidates.query(params![scope_key, requested_root, filter_prefix])?;
        while let Some(row) = rows.next()? {
            let worker = row.get::<_, String>(0)?;
            if exclude_worker.is_some_and(|excluded| excluded.to_string() == worker) {
                continue;
            }
            let label = row.get::<_, String>(1)?;
            let owned_glob = row.get::<_, String>(2)?;
            let owned_prefix = row.get::<_, String>(3)?;
            for (requested_glob, requested_prefix) in &requested {
                if !literal_prefixes_overlap(requested_prefix, &owned_prefix) {
                    continue;
                }
                acc = fold(
                    acc,
                    OwnershipOverlap {
                        worker: parse_worker_id(worker.clone())?,
                        label: WorkerLabel::new(label.clone()),
                        owned_glob: owned_glob.clone(),
                        requested_glob: (*requested_glob).clone(),
                    },
                );
            }
        }
    }
    Ok(acc)
}

pub fn canonicalize_worktree_path(path: &Path) -> PathBuf {
    dunce::canonicalize(path).unwrap_or_else(|_| normalize_path_components(dunce::simplified(path)))
}

fn canonicalize_changed_path(path: &Path) -> PathBuf {
    if let Ok(canonical) = dunce::canonicalize(path) {
        return canonical;
    }
    if let (Some(parent), Some(file_name)) = (path.parent(), path.file_name())
        && let Ok(canonical_parent) = dunce::canonicalize(parent)
    {
        return canonical_parent.join(file_name);
    }
    normalize_path_components(dunce::simplified(path))
}

pub fn normalize_path_components(path: &Path) -> PathBuf {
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

fn normalized_glob_pattern(glob: &str) -> std::borrow::Cow<'_, str> {
    if !glob.split('/').any(|component| component == ".") {
        return std::borrow::Cow::Borrowed(glob);
    }
    std::borrow::Cow::Owned(
        glob.split('/')
            .filter(|component| *component != ".")
            .collect::<Vec<_>>()
            .join("/"),
    )
}

fn longest_required_glob_literal(glob: &str) -> Option<&str> {
    let mut runs = Vec::new();
    let mut run_start = None;
    let mut brace_depth = 0usize;
    let mut escaped = false;
    for (index, character) in glob.char_indices() {
        if escaped {
            escaped = false;
            if let Some(start) = run_start.take() {
                runs.push((start, index));
            }
            continue;
        }
        if brace_depth > 0 {
            if character == '{' {
                brace_depth += 1;
            } else if character == '}' {
                brace_depth -= 1;
            }
            if let Some(start) = run_start.take() {
                runs.push((start, index));
            }
            continue;
        }
        match character {
            '\\' => {
                escaped = true;
                if let Some(start) = run_start.take() {
                    runs.push((start, index));
                }
            }
            '*' | '?' | '/' => {
                if let Some(start) = run_start.take() {
                    runs.push((start, index));
                }
            }
            '[' => {
                if let Some(start) = run_start.take() {
                    runs.push((start, index));
                }
                break;
            }
            '{' => {
                brace_depth = 1;
                if let Some(start) = run_start.take() {
                    runs.push((start, index));
                }
            }
            _ => {
                if run_start.is_none() {
                    run_start = Some(index);
                }
            }
        }
    }
    if let Some(start) = run_start.take() {
        runs.push((start, glob.len()));
    }
    runs.into_iter()
        .max_by_key(|(start, end)| end - start)
        .map(|(start, end)| &glob[start..end])
        .filter(|literal| !literal.is_empty())
        .map(|literal| {
            if literal.len() <= 128 {
                literal
            } else {
                let mut end = 128;
                while !literal.is_char_boundary(end) {
                    end -= 1;
                }
                &literal[..end]
            }
        })
}

fn collect_ownership_edit_overlaps_in(
    connection: &Connection,
    scope: ContextScope,
    changed_files: &[PathBuf],
    worktree_root: Option<&Path>,
    exclude_worker: Option<&WorkerId>,
) -> Result<Vec<OwnershipEditOverlap>> {
    let mut overlaps = fold_ownership_edit_overlaps_in(
        connection,
        scope,
        changed_files,
        worktree_root,
        exclude_worker,
        Vec::new(),
        |mut overlaps, overlap| {
            overlaps.push(overlap);
            overlaps
        },
    )?;
    overlaps.sort_by(|first, second| {
        (&first.worker.0, &first.owned_glob, &first.changed_file).cmp(&(
            &second.worker.0,
            &second.owned_glob,
            &second.changed_file,
        ))
    });
    Ok(overlaps)
}

fn fold_ownership_edit_overlaps_in<T>(
    connection: &Connection,
    scope: ContextScope,
    changed_files: &[PathBuf],
    worktree_root: Option<&Path>,
    exclude_worker: Option<&WorkerId>,
    init: T,
    mut fold: impl FnMut(T, OwnershipEditOverlap) -> T,
) -> Result<T> {
    let scope_key = scope.storage_key();
    let worktree_root = worktree_root.map(canonicalize_worktree_path);
    let mut normalized_files = Vec::with_capacity(changed_files.len());
    let mut seen_files = std::collections::HashSet::new();
    for (index, changed_path) in changed_files.iter().enumerate() {
        let changed_file = normalized_changed_file(changed_path)?;
        let match_paths = if changed_path.is_absolute() {
            let canonical = canonicalize_changed_path(changed_path);
            let lexical = normalize_path_components(dunce::simplified(changed_path));
            let mut paths = vec![canonical];
            if lexical != paths[0] {
                paths.push(lexical);
            }
            paths
        } else {
            vec![changed_path.clone()]
        };
        let mut project_relatives = Vec::new();
        if changed_path.is_absolute()
            && let Some(root) = worktree_root.as_ref()
        {
            for match_path in &match_paths {
                if let Ok(relative) = match_path.strip_prefix(root)
                    && let Ok(relative) = normalized_changed_file(relative)
                    && !project_relatives.contains(&relative)
                {
                    project_relatives.push(relative);
                }
            }
        }
        let scan_files = if changed_path.is_absolute() {
            if project_relatives.is_empty() {
                vec![String::new()]
            } else {
                project_relatives.clone()
            }
        } else {
            vec![changed_file.clone()]
        };
        let absolute_paths = if changed_path.is_absolute() {
            match_paths
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        if seen_files.insert((changed_file.clone(), changed_path.is_absolute())) {
            normalized_files.push((
                index,
                changed_file,
                scan_files,
                project_relatives,
                match_paths,
                absolute_paths,
            ));
        }
    }
    normalized_files.sort_by(|(_, first, _, _, _, _), (_, second, _, _, _, _)| first.cmp(second));
    let mut candidates = connection.prepare_cached(
        "SELECT candidates.worker, candidates.glob_index, candidates.literal_prefix,
                glob_values.owned_glob, candidates.worktree_path, ownership.worker_label
         FROM (
            SELECT worker, glob_index, literal_prefix, required_literal, worktree_path
            FROM ownership_glob_index
            WHERE scope = ?1 AND ?2 <> '' AND root_component = ?2
            UNION
            SELECT worker, glob_index, literal_prefix, required_literal, worktree_path
            FROM ownership_glob_index
            WHERE scope = ?1 AND ?2 <> '' AND root_component = ''
            UNION
            SELECT worker, glob_index, literal_prefix, required_literal, worktree_path
            FROM ownership_glob_index
            WHERE scope = ?1 AND ?2 = ''
            UNION
            SELECT worker, glob_index, literal_prefix, required_literal, worktree_path
            FROM ownership_glob_index
            WHERE scope = ?1 AND (?4 <> '' OR ?5 <> '') AND worktree_path <> '' AND (
                worktree_path = ?4
                OR substr(?4, 1, length(worktree_path) + 1) = worktree_path || '/'
                OR substr(?4, 1, length(worktree_path) + 1) = worktree_path || char(92)
                OR worktree_path = ?5
                OR substr(?5, 1, length(worktree_path) + 1) = worktree_path || '/'
                OR substr(?5, 1, length(worktree_path) + 1) = worktree_path || char(92)
            )
         ) candidates
         JOIN ownership ON ownership.scope = ?1 AND ownership.worker = candidates.worker
         JOIN ownership_glob_values glob_values
            ON glob_values.scope = ?1
            AND glob_values.worker = candidates.worker
            AND glob_values.glob_index = candidates.glob_index
         WHERE (?6 = ''
            OR candidates.required_literal = ''
            OR instr(?6, candidates.required_literal) > 0
            OR (?4 <> '' AND instr(?4, candidates.required_literal) > 0)
            OR (?5 <> '' AND instr(?5, candidates.required_literal) > 0))
           AND (
            ?3 = ''
            OR candidates.literal_prefix = ''
            OR candidates.literal_prefix = ?3
            OR substr(?3, 1, length(candidates.literal_prefix) + 1) = candidates.literal_prefix || '/'
            OR substr(candidates.literal_prefix, 1, length(?3) + 1) = ?3 || '/'
            OR ((?4 <> '' OR ?5 <> '') AND candidates.worktree_path <> '' AND (
                candidates.worktree_path = ?4
                OR substr(?4, 1, length(candidates.worktree_path) + 1) = candidates.worktree_path || '/'
                OR substr(?4, 1, length(candidates.worktree_path) + 1) = candidates.worktree_path || char(92)
                OR candidates.worktree_path = ?5
                OR substr(?5, 1, length(candidates.worktree_path) + 1) = candidates.worktree_path || '/'
                OR substr(?5, 1, length(candidates.worktree_path) + 1) = candidates.worktree_path || char(92)
            ))
           )
         ORDER BY candidates.worker, candidates.glob_index",
    )?;
    let mut matcher_cache: std::collections::HashMap<Arc<str>, Arc<globset::GlobMatcher>> =
        std::collections::HashMap::new();
    let mut acc = init;
    for (index, changed_file, scan_files, project_relatives, match_paths, absolute_paths) in
        normalized_files
    {
        let changed_path = &changed_files[index];
        let first_absolute = absolute_paths.first().map(String::as_str).unwrap_or("");
        let second_absolute = absolute_paths.get(1).map(String::as_str).unwrap_or("");
        let mut seen_candidates = std::collections::HashSet::new();
        for scan_file in scan_files {
            let changed_prefix = if scan_file.is_empty() {
                String::new()
            } else {
                ownership_literal_prefix(&scan_file)
            };
            let changed_root = ownership_root_component(&changed_prefix);
            let mut rows = candidates.query(params![
                scope_key,
                changed_root,
                changed_prefix,
                first_absolute,
                second_absolute,
                scan_file
            ])?;
            while let Some(row) = rows.next()? {
                let worker = row.get::<_, String>(0)?;
                let glob_index = row.get::<_, i64>(1)? as usize;
                if exclude_worker.is_some_and(|excluded| excluded.to_string() == worker) {
                    continue;
                }
                let owned_prefix = row.get::<_, String>(2)?;
                let owned_glob = row.get::<_, String>(3)?;
                let worktree_path = row.get::<_, Option<String>>(4)?;
                let label = row.get::<_, String>(5)?;
                let worker_id = parse_worker_id(worker.clone())?;
                let normalized_glob = normalized_glob_pattern(&owned_glob);
                let exact_glob = !normalized_glob
                    .chars()
                    .any(|character| matches!(character, '*' | '?' | '[' | ']' | '{' | '}' | '\\'));
                let required_literal = longest_required_glob_literal(&normalized_glob);
                let mut worktree_relatives = Vec::new();
                if changed_path.is_absolute()
                    && let Some(worktree) = worktree_path.as_deref()
                {
                    for match_path in &match_paths {
                        if let Ok(relative) = match_path.strip_prefix(worktree)
                            && let Ok(relative) = normalized_changed_file(relative)
                            && !worktree_relatives.contains(&relative)
                        {
                            worktree_relatives.push(relative);
                        }
                    }
                }
                if !literal_prefixes_overlap(&changed_prefix, &owned_prefix)
                    && worktree_relatives.is_empty()
                {
                    continue;
                }
                if !seen_candidates.insert((worker.clone(), glob_index)) {
                    continue;
                }
                let contains_required_literal = |candidate: &str| {
                    required_literal.is_none_or(|literal| candidate.contains(literal))
                };
                if !contains_required_literal(&changed_file)
                    && !worktree_relatives
                        .iter()
                        .any(|relative| contains_required_literal(relative))
                    && !project_relatives
                        .iter()
                        .any(|relative| contains_required_literal(relative))
                {
                    continue;
                }
                let matcher = if exact_glob {
                    None
                } else if let Some(matcher) = matcher_cache.get(normalized_glob.as_ref()) {
                    Some(matcher.clone())
                } else {
                    let Some(matcher) = globset::Glob::new(normalized_glob.as_ref())
                        .map(|glob| Arc::new(glob.compile_matcher()))
                        .ok()
                    else {
                        continue;
                    };
                    if matcher_cache.len() < 16 {
                        matcher_cache.insert(Arc::from(normalized_glob.as_ref()), matcher.clone());
                    }
                    Some(matcher)
                };
                let glob_matches = |candidate: &str| match &matcher {
                    Some(matcher) => matcher.is_match(candidate),
                    None => candidate == normalized_glob.as_ref(),
                };
                let matches_worktree_relative = worktree_relatives
                    .iter()
                    .any(|relative| glob_matches(relative));
                let matches_project_relative = project_relatives
                    .iter()
                    .any(|relative| glob_matches(relative));
                if !glob_matches(&changed_file)
                    && !matches_worktree_relative
                    && !matches_project_relative
                {
                    continue;
                }
                acc = fold(
                    acc,
                    OwnershipEditOverlap {
                        worker: worker_id,
                        label: WorkerLabel::new(label),
                        owned_glob,
                        changed_file: changed_file.clone(),
                    },
                );
            }
        }
    }
    Ok(acc)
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
    worktree_path: &str,
    globs: &[String],
) -> Result<()> {
    let mut statement = connection.prepare_cached(
        "INSERT INTO ownership_glob_index(
            scope, root_component, worker, glob_index, literal_prefix, required_literal, worktree_path
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    let mut values_statement = connection.prepare_cached(
        "INSERT INTO ownership_glob_values(scope, worker, glob_index, owned_glob)
         VALUES (?1, ?2, ?3, ?4)",
    )?;
    for (index, glob) in globs.iter().enumerate() {
        let literal_prefix = ownership_literal_prefix(glob);
        let index = index as i64;
        statement.execute(params![
            scope,
            ownership_root_component(&literal_prefix),
            worker,
            index,
            literal_prefix,
            longest_required_glob_literal(&normalized_glob_pattern(glob)).unwrap_or(""),
            worktree_path,
        ])?;
        values_statement.execute(params![scope, worker, index, glob])?;
    }
    Ok(())
}

fn migrate_context_schema(connection: &mut Connection) -> Result<()> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = transaction.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version >= 13 {
        transaction.commit()?;
        return Ok(());
    }

    if table_exists(&transaction, "handoffs")? {
        if !table_has_column(&transaction, "handoffs", "summary_preview")? {
            transaction.execute_batch(
                "ALTER TABLE handoffs ADD COLUMN summary_preview TEXT NOT NULL DEFAULT '';",
            )?;
        }
        if !table_has_column(&transaction, "handoffs", "worker_label")? {
            transaction.execute_batch(
                "ALTER TABLE handoffs ADD COLUMN worker_label TEXT NOT NULL DEFAULT '';",
            )?;
        }
        let workers: Vec<(String, String, String)> = {
            let mut statement =
                transaction.prepare("SELECT scope, worker, worker_label FROM handoffs")?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        for (scope, worker, worker_label) in workers {
            let canonical = worker.parse::<uuid::Uuid>().is_ok();
            if canonical && !worker_label.is_empty() {
                continue;
            }
            let label = if worker_label.is_empty() {
                worker.clone()
            } else {
                worker_label
            };
            let worker_id = if canonical {
                worker.clone()
            } else {
                deterministic_worker_id(&WorkerLabel::new(&label)).to_string()
            };
            transaction.execute(
                "UPDATE handoffs SET worker = ?3, worker_label = ?4
                 WHERE scope = ?1 AND worker = ?2",
                params![scope, worker, worker_id, label],
            )?;
        }
        transaction.execute(
            "UPDATE handoffs SET summary_preview = substr(summary, 1, 160)
             WHERE summary_preview = '' AND summary <> ''",
            [],
        )?;
    }

    if version < 11
        && table_exists(&transaction, "ownership_glob_index")?
        && !table_has_column(&transaction, "ownership_glob_index", "worktree_path")?
    {
        transaction.execute_batch(
            "ALTER TABLE ownership_glob_index ADD COLUMN worktree_path TEXT NOT NULL DEFAULT '';",
        )?;
    }

    if table_exists(&transaction, "ownership")? {
        if !table_has_column(&transaction, "ownership", "worker_label")? {
            transaction.execute_batch(
                "ALTER TABLE ownership ADD COLUMN worker_label TEXT NOT NULL DEFAULT '';",
            )?;
        }
        if !table_has_column(&transaction, "ownership", "owned_globs_preview")? {
            transaction.execute_batch(
                "ALTER TABLE ownership ADD COLUMN owned_globs_preview TEXT NOT NULL DEFAULT '';",
            )?;
        }
        let workers: Vec<(String, String, String, Option<String>)> = {
            let mut statement = transaction
                .prepare("SELECT scope, worker, worker_label, worktree_path FROM ownership")?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        for (scope, worker, worker_label, worktree) in workers {
            let canonical = worker.parse::<uuid::Uuid>().is_ok();
            if canonical && !worker_label.is_empty() {
                continue;
            }
            if worktree.is_none() {
                return Err(invalid(
                    "cannot migrate ownership row without a worktree path to the canonical schema",
                ));
            }
            let label = if worker_label.is_empty() {
                worker.clone()
            } else {
                worker_label
            };
            let worker_id = if canonical {
                worker.clone()
            } else {
                deterministic_worker_id(&WorkerLabel::new(&label)).to_string()
            };
            transaction.execute(
                "UPDATE ownership SET worker = ?3, worker_label = ?4
                 WHERE scope = ?1 AND worker = ?2",
                params![scope, worker, worker_id, label],
            )?;
        }
        let ownership_keys: Vec<(String, String, Option<String>)> = {
            let mut statement =
                transaction.prepare("SELECT scope, worker, worktree_path FROM ownership")?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        for (scope, worker, _worktree) in ownership_keys {
            let globs_json: String = transaction.query_row(
                "SELECT owned_globs_json FROM ownership WHERE scope = ?1 AND worker = ?2",
                params![scope, worker],
                |row| row.get(0),
            )?;
            let Ok(parsed_globs) = serde_json::from_str::<Vec<String>>(&globs_json) else {
                continue;
            };
            let original_len = parsed_globs.len();
            let mut seen_globs = std::collections::HashSet::new();
            let globs = parsed_globs
                .into_iter()
                .filter(|glob| seen_globs.insert(glob.clone()))
                .collect::<Vec<_>>();
            if globs.len() == original_len {
                continue;
            }
            let deduped_json = serde_json::to_string(&globs)?;
            let globs_preview = inline_preview(
                &globs
                    .iter()
                    .map(|glob| glob.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
            );
            transaction.execute(
                "UPDATE ownership SET owned_globs_json = ?3, owned_globs_preview = ?4
                 WHERE scope = ?1 AND worker = ?2",
                params![scope, worker, deduped_json, globs_preview],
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

    if table_exists(&transaction, "entries")? {
        let entries: Vec<(String, String, String)> = {
            let mut statement = transaction.prepare(
                "SELECT scope, key, author_worker FROM entries WHERE author_worker IS NOT NULL",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        for (scope, key, worker) in entries {
            if worker.parse::<uuid::Uuid>().is_ok() {
                continue;
            }
            let worker_id = deterministic_worker_id(&WorkerLabel::new(&worker)).to_string();
            transaction.execute(
                "UPDATE entries SET author_worker = ?3 WHERE scope = ?1 AND key = ?2",
                params![scope, key, worker_id],
            )?;
        }
    }

    if table_exists(&transaction, "context_events")? {
        let events: Vec<(i64, String)> = {
            let mut statement = transaction
                .prepare("SELECT id, worker FROM context_events WHERE worker IS NOT NULL")?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        for (id, worker) in events {
            if worker.parse::<uuid::Uuid>().is_ok() {
                continue;
            }
            let worker_id = deterministic_worker_id(&WorkerLabel::new(&worker)).to_string();
            transaction.execute(
                "UPDATE context_events SET worker = ?2 WHERE id = ?1",
                params![id, worker_id],
            )?;
        }
    }

    if version < 3 && table_exists(&transaction, "handoffs")? {
        transaction.execute_batch("DROP INDEX IF EXISTS handoffs_scope_preamble;")?;
    }
    if version < 5 && table_exists(&transaction, "ownership")? {
        transaction.execute_batch("DROP INDEX IF EXISTS ownership_scope_preamble;")?;
    }
    transaction.execute_batch(
        "CREATE TABLE IF NOT EXISTS ownership_glob_index (
            scope TEXT NOT NULL,
            root_component TEXT NOT NULL,
            worker TEXT NOT NULL,
            glob_index INTEGER NOT NULL,
            literal_prefix TEXT NOT NULL,
            required_literal TEXT NOT NULL DEFAULT '',
            worktree_path TEXT NOT NULL DEFAULT '',
            PRIMARY KEY (scope, root_component, worker, glob_index)
        ) STRICT, WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS ownership_glob_values (
            scope TEXT NOT NULL,
            worker TEXT NOT NULL,
            glob_index INTEGER NOT NULL,
            owned_glob TEXT NOT NULL,
            PRIMARY KEY (scope, worker, glob_index)
        ) STRICT, WITHOUT ROWID;",
    )?;
    if table_exists(&transaction, "ownership_glob_index")?
        && !table_has_column(&transaction, "ownership_glob_index", "required_literal")?
    {
        transaction.execute_batch(
            "ALTER TABLE ownership_glob_index ADD COLUMN required_literal TEXT NOT NULL DEFAULT '';",
        )?;
    }
    if version < 13 && table_exists(&transaction, "ownership")? {
        transaction.execute("DELETE FROM ownership_glob_index", [])?;
        transaction.execute("DELETE FROM ownership_glob_values", [])?;
        let keys: Vec<(String, String, Option<String>)> = {
            let mut statement = transaction.prepare(
                "SELECT scope, worker, worktree_path FROM ownership ORDER BY scope, worker",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        for (scope, worker, worktree) in keys {
            let globs_json: String = transaction.query_row(
                "SELECT owned_globs_json FROM ownership WHERE scope = ?1 AND worker = ?2",
                params![scope, worker],
                |row| row.get(0),
            )?;
            let globs: Vec<String> = serde_json::from_str(&globs_json)?;
            let stored_worktree = worktree.as_deref().unwrap_or("");
            let canonical_worktree = canonicalize_worktree_path(Path::new(stored_worktree));
            let canonical_worktree = canonical_worktree
                .to_str()
                .unwrap_or(stored_worktree)
                .to_owned();
            if canonical_worktree != stored_worktree {
                transaction.execute(
                    "UPDATE ownership SET worktree_path = ?3 WHERE scope = ?1 AND worker = ?2",
                    params![scope, worker, canonical_worktree],
                )?;
            }
            insert_ownership_index_rows(
                &transaction,
                &scope,
                &worker,
                &canonical_worktree,
                &globs,
            )?;
        }
    }
    if version < 7 && table_exists(&transaction, "entries")? {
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
    if version < 9
        && table_exists(&transaction, "briefs")?
        && !table_has_column(&transaction, "briefs", "preamble_preview")?
    {
        transaction.execute_batch(
            "ALTER TABLE briefs ADD COLUMN preamble_preview TEXT NOT NULL DEFAULT '';",
        )?;
    }
    if version < 12 && table_exists(&transaction, "briefs")? {
        let scopes: Vec<String> = {
            let mut statement = transaction.prepare("SELECT scope FROM briefs ORDER BY scope")?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        for scope in scopes {
            for (kind, column) in [
                ("constraint", "constraints_json"),
                ("verification", "verification_json"),
            ] {
                transaction.execute(
                    "DELETE FROM brief_items WHERE scope = ?1 AND kind = ?2",
                    params![scope, kind],
                )?;
                transaction.execute(
                    "DELETE FROM brief_item_previews WHERE scope = ?1 AND kind = ?2",
                    params![scope, kind],
                )?;
                let query = format!(
                    "SELECT json_each.value FROM briefs, json_each(briefs.{column})
                     WHERE scope = ?1 ORDER BY json_each.key"
                );
                let mut statement = transaction.prepare(&query)?;
                let mut rows = statement.query(params![scope])?;
                let mut insert = transaction.prepare(
                    "INSERT INTO brief_items(scope, kind, item_index, value)
                     VALUES (?1, ?2, ?3, ?4)",
                )?;
                let mut insert_preview = transaction.prepare(
                    "INSERT INTO brief_item_previews(scope, kind, item_index, value_preview)
                     VALUES (?1, ?2, ?3, ?4)",
                )?;
                let mut index = 0_i64;
                while let Some(row) = rows.next()? {
                    let value = row.get::<_, String>(0)?;
                    insert.execute(params![scope, kind, index, value])?;
                    insert_preview.execute(params![
                        scope,
                        kind,
                        index,
                        brief_item_preview(&value)
                    ])?;
                    index += 1;
                }
            }
            let goal: String = transaction.query_row(
                "SELECT goal FROM briefs WHERE scope = ?1",
                params![scope],
                |row| row.get(0),
            )?;
            let preview = merged_brief_preamble_preview(&transaction, &scope, &goal, None, None)?;
            transaction.execute(
                "UPDATE briefs SET preamble_preview = ?2 WHERE scope = ?1",
                params![scope, preview],
            )?;
        }
        if table_has_column(&transaction, "briefs", "constraints_json")? {
            transaction.execute_batch(
                "ALTER TABLE briefs DROP COLUMN constraints_json;
                 ALTER TABLE briefs DROP COLUMN verification_json;",
            )?;
        }
    }
    transaction.pragma_update(None, "user_version", 13)?;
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

fn invalid(message: impl Into<String>) -> ContextError {
    ContextError::InvalidInput(message.into())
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
    let key: String = row.get(0)?;
    let value: String = row.get(1)?;
    let author_worker = row
        .get::<_, Option<String>>(2)?
        .map(|worker| {
            worker
                .parse()
                .map_err(|error: uuid::Error| rusqlite::types::FromSqlError::Other(error.into()))
        })
        .transpose()?;
    Ok(ContextEntry {
        key: shared_text(&key),
        value: shared_text(&value),
        author_worker,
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
    if output.len() < max_bytes && !output.ends_with('\n') {
        output.push('\n');
    }
}

fn status_name(status: VerificationStatus) -> &'static str {
    match status {
        VerificationStatus::Unknown => "unknown",
        VerificationStatus::Ok => "ok",
        VerificationStatus::Blocked => "blocked",
        VerificationStatus::Failed => "failed",
    }
}

fn parse_status(status: &str) -> Result<VerificationStatus> {
    match status {
        "unknown" => Ok(VerificationStatus::Unknown),
        "ok" => Ok(VerificationStatus::Ok),
        "blocked" => Ok(VerificationStatus::Blocked),
        "failed" => Ok(VerificationStatus::Failed),
        _ => Err(invalid("unknown verification status in context store")),
    }
}

fn update_kind_name(kind: ContextUpdateKind) -> &'static str {
    kind.slug()
}

fn parse_update_kind(kind: &str) -> Result<ContextUpdateKind> {
    kind.parse()
        .map_err(|_| invalid("unknown update kind in context store"))
}

pub fn update_json(update: &ContextUpdate) -> serde_json::Value {
    json!({
        "type": "context_updated",
        "sequence": update.sequence,
        "scope": update.scope.to_string(),
        "kind": update.kind,
        "subject": update.subject,
        "worker": update.worker,
        "updated_at": update.updated_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use hl_core::{OrchestrationRunId, ProjectId};

    fn scope() -> ContextScope {
        ContextScope::Run(OrchestrationRunId::from_u128(42))
    }

    fn store() -> (tempfile::TempDir, ContextStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = ContextStore::open(dir.path()).unwrap();
        (dir, store)
    }

    fn labeled_worker(label: &'static str) -> (WorkerId, WorkerLabel) {
        let label = WorkerLabel::new(label);
        (deterministic_worker_id(&label), label)
    }

    fn ownership_record(label: &'static str, globs: &[&str]) -> OwnershipRecord {
        let (worker, label) = labeled_worker(label);
        OwnershipRecord {
            worker,
            label,
            worktree: PathBuf::from("/tmp/worktree"),
            branch: None,
            globs: globs.iter().map(|glob| shared_text(glob)).collect(),
        }
    }

    #[cfg(windows)]
    #[test]
    fn worktree_paths_use_user_facing_windows_form() {
        let path = canonicalize_worktree_path(Path::new(
            r"\\?\C:\hyperlattice-test-worktree-that-does-not-exist",
        ));
        assert_eq!(
            path,
            PathBuf::from(r"C:\hyperlattice-test-worktree-that-does-not-exist")
        );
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
            shared_texts(&["legacy constraint".to_owned()])
        );
        assert!(!table_has_column(&store.connection, "briefs", "constraints_json").unwrap());
        assert!(!table_has_column(&store.connection, "briefs", "verification_json").unwrap());
        for table in ["brief_items", "brief_item_previews"] {
            let rows: i64 = store
                .connection
                .query_row(
                    &format!("SELECT count(*) FROM {table} WHERE scope = ?1"),
                    params![scope().storage_key()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(rows, 2);
        }
    }

    #[test]
    fn brief_previews_are_regenerated_when_the_budget_expands() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("context.sqlite3");
        let constraint = "x".repeat(20000);
        {
            let connection = rusqlite::Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE briefs (
                        scope TEXT PRIMARY KEY,
                        goal TEXT NOT NULL,
                        constraints_json TEXT NOT NULL,
                        verification_json TEXT NOT NULL,
                        preamble_preview TEXT NOT NULL DEFAULT '',
                        updated_at INTEGER NOT NULL
                    ) STRICT, WITHOUT ROWID;
                    PRAGMA user_version = 8;",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO briefs VALUES (?1, 'legacy goal', ?2, '[\"cargo test\"]', 'short preview', 0)",
                    params![
                        scope().storage_key(),
                        serde_json::to_string(&[&constraint]).unwrap()
                    ],
                )
                .unwrap();
        }
        let store = ContextStore::open_database(&path).unwrap();
        let preview_len: i64 = store
            .connection
            .query_row(
                "SELECT length(preamble_preview) FROM briefs WHERE scope = ?1",
                params![scope().storage_key()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(preview_len as usize, BRIEF_PREAMBLE_PREVIEW_BYTES);
        let preamble = store.render_preamble(scope(), 8192).unwrap();
        assert!(preamble.contains(&"x".repeat(5000)), "{preamble}");
    }

    #[test]
    fn shared_literal_filter_prefix_preserves_unicode_boundaries() {
        assert_eq!(
            shared_literal_filter_prefix(&["src/café/**", "src/cafê/**"]),
            "src"
        );
        assert_eq!(
            shared_literal_filter_prefix(&["src/feature"]),
            "src/feature"
        );
        assert_eq!(
            shared_literal_filter_prefix(&["src/feature", "src/feature"]),
            "src/feature"
        );
    }

    #[test]
    fn required_glob_literals_skip_wildcard_alternatives() {
        assert_eq!(
            longest_required_glob_literal("src/*worker-0000xxxxxxxx/**"),
            Some("worker-0000xxxxxxxx")
        );
        assert_eq!(
            longest_required_glob_literal("src/{alpha,beta}/**"),
            Some("src")
        );
        assert_eq!(longest_required_glob_literal("**"), None);
        assert_eq!(
            longest_required_glob_literal("src/[[:digit:]abcdef]*.rs"),
            Some("src")
        );
    }

    #[test]
    fn ownership_index_values_are_backfilled() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("context.sqlite3");
        let (worker, label) = labeled_worker("worker-a");
        {
            let connection = Connection::open(&database).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE ownership (
                        scope TEXT NOT NULL,
                        worker TEXT NOT NULL,
                        worker_label TEXT NOT NULL,
                        worktree_path TEXT NOT NULL,
                        branch TEXT,
                        owned_globs_json TEXT NOT NULL,
                        owned_globs_preview TEXT NOT NULL DEFAULT '',
                        updated_at INTEGER NOT NULL,
                        PRIMARY KEY (scope, worker)
                    ) STRICT, WITHOUT ROWID;
                    CREATE TABLE ownership_glob_index (
                        scope TEXT NOT NULL,
                        root_component TEXT NOT NULL,
                        worker TEXT NOT NULL,
                        glob_index INTEGER NOT NULL,
                        literal_prefix TEXT NOT NULL,
                        worktree_path TEXT NOT NULL DEFAULT '',
                        PRIMARY KEY (scope, root_component, worker, glob_index)
                    ) STRICT, WITHOUT ROWID;
                    PRAGMA user_version = 12;",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO ownership(
                        scope, worker, worker_label, worktree_path, branch, owned_globs_json,
                        owned_globs_preview, updated_at
                     ) VALUES (?1, ?2, ?3, '/tmp/worktree', NULL, '[\"src/**\"]', 'src/**', 0)",
                    params![scope().storage_key(), worker.to_string(), label.to_string()],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO ownership_glob_index(
                        scope, root_component, worker, glob_index, literal_prefix, worktree_path
                     ) VALUES (?1, 'src', ?2, 0, 'src', '/tmp/worktree')",
                    params![scope().storage_key(), worker.to_string()],
                )
                .unwrap();
        }
        let store = ContextStore::open_database(&database).unwrap();
        let indexed_glob: String = store
            .connection
            .query_row(
                "SELECT owned_glob FROM ownership_glob_values WHERE scope = ?1 LIMIT 1",
                params![scope().storage_key()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(indexed_glob, "src/**");
        let required_literal: String = store
            .connection
            .query_row(
                "SELECT required_literal FROM ownership_glob_index WHERE scope = ?1 LIMIT 1",
                params![scope().storage_key()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(required_literal, "src");
        assert_eq!(
            store
                .ownership_overlaps(scope(), &["src/lib.rs".to_owned()], None)
                .unwrap()
                .len(),
            1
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
        let (_worker_id, worker) = labeled_worker("worker-a");
        let worker = deterministic_worker_id(&worker);
        let first = store
            .set_entry(scope(), "contract", "v1", Some(&worker))
            .unwrap();
        assert_eq!(first.version, 1);
        let second = store
            .set_entry(scope(), "contract", "v2", Some(&worker))
            .unwrap();
        assert_eq!(second.version, 2);
        let loaded = store.entry(scope(), "contract").unwrap().unwrap();
        assert_eq!(loaded.value.as_ref(), "v2");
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
            worker: labeled_worker("worker-a").0,
            summary: "store implemented".into(),
            changed_files: vec![PathBuf::from("crates/engine/src/context.rs")],
            branch: Some("branch".into()),
            verification_status: VerificationStatus::Ok,
            open_questions: vec!["ship it?".into()],
            updated_at: chrono::Utc::now(),
        };
        store
            .record_handoff(scope(), &handoff, &labeled_worker("worker-a").1)
            .unwrap();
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
        assert_eq!(merged.goal.as_ref(), "second goal");
        assert_eq!(merged.constraints, shared_texts(&["constraint".to_owned()]));
        assert_eq!(
            merged.verification_commands,
            shared_texts(&["verify".to_owned()])
        );
        let preamble = store.render_preamble(scope(), 4096).unwrap();
        assert!(preamble.contains("Goal: second goal"), "{preamble}");
        assert!(preamble.contains("- constraint"), "{preamble}");
        assert!(preamble.contains("- verify"), "{preamble}");
    }

    #[test]
    fn compact_brief_merge_preserves_unspecified_items() {
        let (_dir, mut store) = store();
        let constraint = format!("constraint-{}-tail", "x".repeat(20000));
        store
            .set_brief(
                scope(),
                "first goal",
                std::slice::from_ref(&constraint),
                &["verify".to_owned()],
            )
            .unwrap();
        store
            .merge_brief_compact(scope(), "second goal", None, None)
            .unwrap();
        let brief = store.brief(scope()).unwrap().unwrap();
        assert_eq!(
            brief.constraints,
            shared_texts(std::slice::from_ref(&constraint))
        );
        assert_eq!(
            brief.verification_commands,
            shared_texts(&["verify".to_owned()])
        );
        let preview: String = store
            .connection
            .query_row(
                "SELECT preamble_preview FROM briefs WHERE scope = ?1",
                params![scope().storage_key()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            preview,
            brief_preamble_preview(
                "second goal",
                &brief.constraints,
                &brief.verification_commands
            )
        );

        store
            .merge_brief_compact(
                scope(),
                "third goal",
                Some(&["replacement".to_owned()]),
                None,
            )
            .unwrap();
        let brief = store.brief(scope()).unwrap().unwrap();
        assert_eq!(brief.constraints, shared_texts(&["replacement".to_owned()]));
        assert_eq!(
            brief.verification_commands,
            shared_texts(&["verify".to_owned()])
        );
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
        let constraint = "x".repeat(20000);
        store
            .set_brief(
                scope(),
                "goal",
                std::slice::from_ref(&constraint),
                &["verify".to_owned()],
            )
            .unwrap();
        let preamble = store.render_preamble(scope(), 32768).unwrap();
        assert!(preamble.contains(&constraint), "{preamble}");
        assert!(preamble.contains("- verify"), "{preamble}");
    }

    #[test]
    fn streamed_large_brief_preamble_matches_full_rendering() {
        let (_dir, mut store) = store();
        let constraint = format!("{}😀{}tail", "x".repeat(16300), "y".repeat(4096));
        store
            .set_brief(
                scope(),
                "goal",
                std::slice::from_ref(&constraint),
                &["verify😀".to_owned()],
            )
            .unwrap();
        let brief = store.brief(scope()).unwrap().unwrap();
        for max_bytes in (16385..17000).chain([20000, 32768]) {
            let actual = store.render_preamble(scope(), max_bytes).unwrap();
            let mut expected = String::new();
            push_bounded(&mut expected, "# Shared context\n", max_bytes);
            push_bounded(&mut expected, &format!("Scope: {}\n", scope()), max_bytes);
            push_brief_preamble(
                &mut expected,
                &brief.goal,
                &brief.constraints,
                &brief.verification_commands,
                max_bytes,
            );
            push_bounded(
                &mut expected,
                &format!(
                    "Context keys (fetch values on demand with `hyperlattice context get <key> --run {}`):\n",
                    OrchestrationRunId::from_u128(42)
                ),
                max_bytes,
            );
            assert_eq!(actual, expected, "max_bytes={max_bytes}");
        }
    }

    #[test]
    fn truncated_preamble_lines_do_not_concatenate_sections() {
        let (_dir, mut store) = store();
        store
            .set_brief(
                scope(),
                "goal",
                &[format!("{}😀{}", "x".repeat(10), "x".repeat(20000))],
                &["verify".to_owned()],
            )
            .unwrap();
        store
            .set_ownership(scope(), &ownership_record("worker-a", &["src/**"]))
            .unwrap();
        let preamble = store.render_preamble(scope(), 103).unwrap();
        assert!(preamble.len() <= 103);
        assert!(preamble.contains("\nO"), "{preamble}");
        assert!(!preamble.contains("xOw"), "{preamble}");
    }

    #[test]
    fn preamble_uses_bounded_single_line_handoff_previews() {
        let (_dir, mut store) = store();
        let handoff = HandoffRecord {
            worker: labeled_worker("worker-a").0,
            summary: shared_text(&format!("start\n{}tail", "x".repeat(200))),
            changed_files: vec![PathBuf::from("large-file-list-not-injected")],
            branch: None,
            verification_status: VerificationStatus::Blocked,
            open_questions: vec!["questions-not-injected".into()],
            updated_at: chrono::Utc::now(),
        };
        store
            .record_handoff(scope(), &handoff, &labeled_worker("worker-a").1)
            .unwrap();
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
        let (worker, label) = labeled_worker("worker-a");
        let ownership = OwnershipRecord {
            worker,
            label,
            worktree: PathBuf::from("/tmp/worktree"),
            branch: None,
            globs: vec![
                format!("first\n{}tail", "x".repeat(200)).into(),
                "second-not-injected".into(),
            ],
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
        let (worker, label) = labeled_worker("worker-a");
        let ownership = OwnershipRecord {
            worker,
            label,
            worktree: PathBuf::from("/tmp/worktree"),
            branch: None,
            globs: vec!["crates/foo  bar/**".into()],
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
                     ) VALUES (?1, 'legacy-owner', '/tmp/legacy-owner', NULL, '[\"legacy-alpha\",\"legacy-beta\"]', 1)",
                    params![scope().storage_key()],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO ownership(
                        scope, worker, worktree_path, branch, owned_globs_json, updated_at
                     ) VALUES (?1, 'empty-owner', '/tmp/empty-owner', NULL, '[]', 1)",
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
            record.label == WorkerLabel::new("legacy-owner")
                && record
                    .globs
                    .iter()
                    .map(|glob| glob.as_ref())
                    .eq(["legacy-alpha", "legacy-beta"])
        }));
        assert!(ownership.iter().any(|record| {
            record.label == WorkerLabel::new("empty-owner") && record.globs.is_empty()
        }));
        let overlaps = store
            .ownership_overlaps(scope(), &["legacy-alpha".to_owned()], None)
            .unwrap();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(overlaps[0].label, WorkerLabel::new("legacy-owner"));
    }

    #[test]
    fn inline_previews_replace_unicode_line_separators() {
        assert_eq!(
            inline_text("start\u{2028}middle\u{2029}end"),
            "start middle end"
        );
    }

    #[test]
    fn ownership_overlap_prefix_filter_skips_disjoint_claim_payloads() {
        let (_dir, store) = store();
        let scope_key = scope().storage_key();
        let worker = labeled_worker("worker-a").0.to_string();
        store
            .connection
            .execute(
                "INSERT INTO ownership(
                    scope, worker, worker_label, worktree_path, branch, owned_globs_json,
                    owned_globs_preview, updated_at
                 ) VALUES (?1, ?2, 'worker-a', '/tmp/worktree', NULL, 'not-json', 'other', 0)",
                params![scope_key, worker],
            )
            .unwrap();
        store
            .connection
            .execute(
                "INSERT INTO ownership_glob_index(
                    scope, root_component, worker, glob_index, literal_prefix
                 ) VALUES (?1, 'src', ?2, 0, 'src/other')",
                params![scope_key, worker],
            )
            .unwrap();
        store
            .connection
            .execute(
                "INSERT INTO ownership_glob_values(scope, worker, glob_index, owned_glob)
                 VALUES (?1, ?2, 0, 'src/other')",
                params![scope_key, worker],
            )
            .unwrap();
        assert!(
            store
                .ownership_overlaps(scope(), &["src/lib.rs".to_owned()], None)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn ownership_overlap_streams_dedupe_legacy_duplicate_rows_and_requests() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("context.sqlite3");
        let (worker, label) = labeled_worker("worker-a");
        {
            let connection = Connection::open(&database).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE ownership (
                        scope TEXT NOT NULL,
                        worker TEXT NOT NULL,
                        worker_label TEXT NOT NULL DEFAULT '',
                        worktree_path TEXT,
                        branch TEXT,
                        owned_globs_json TEXT NOT NULL,
                        owned_globs_preview TEXT NOT NULL DEFAULT '',
                        updated_at INTEGER NOT NULL,
                        PRIMARY KEY (scope, worker)
                    ) STRICT, WITHOUT ROWID;
                    CREATE TABLE ownership_glob_index (
                        scope TEXT NOT NULL,
                        root_component TEXT NOT NULL,
                        worker TEXT NOT NULL,
                        glob_index INTEGER NOT NULL,
                        literal_prefix TEXT NOT NULL,
                        PRIMARY KEY (scope, root_component, worker, glob_index)
                    ) STRICT, WITHOUT ROWID;
                    PRAGMA user_version = 9;",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO ownership(
                        scope, worker, worker_label, worktree_path, branch, owned_globs_json,
                        owned_globs_preview, updated_at
                     ) VALUES (?1, ?2, ?3, '/tmp/worktree', NULL, ?4, 'src/**', 0)",
                    params![
                        scope().storage_key(),
                        worker.to_string(),
                        label.to_string(),
                        serde_json::to_string(&["src/**", "src/**"]).unwrap()
                    ],
                )
                .unwrap();
            for glob_index in 0..2 {
                connection
                    .execute(
                        "INSERT INTO ownership_glob_index(
                            scope, root_component, worker, glob_index, literal_prefix
                         ) VALUES (?1, 'src', ?2, ?3, 'src')",
                        params![scope().storage_key(), worker.to_string(), glob_index],
                    )
                    .unwrap();
            }
        }
        let store = ContextStore::open_database(&database).unwrap();
        assert_eq!(store.ownership(scope()).unwrap()[0].globs.len(), 1);
        let indexed_worktree: String = store
            .connection
            .query_row(
                "SELECT worktree_path FROM ownership_glob_index WHERE scope = ?1 LIMIT 1",
                params![scope().storage_key()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(indexed_worktree, "/tmp/worktree");
        let requested = vec!["src/**".to_owned(), "src/**".to_owned()];
        let collected = store.ownership_overlaps(scope(), &requested, None).unwrap();
        assert_eq!(collected.len(), 1);
        let rows = store
            .fold_ownership_overlaps(scope(), &requested, None, 0usize, |rows, _| rows + 1)
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[test]
    fn claim_ownership_streams_atomic_overlap_results() {
        let (_dir, mut store) = store();
        store
            .set_ownership(scope(), &ownership_record("worker-a", &["src/**"]))
            .unwrap();
        let rows = store
            .claim_ownership_with_overlap_fold(
                scope(),
                &ownership_record("worker-b", &["src/lib.rs"]),
                0usize,
                |rows, overlap| {
                    assert_eq!(overlap.owned_glob, "src/**");
                    rows + 1
                },
            )
            .unwrap();
        assert_eq!(rows, 1);
        assert_eq!(store.ownership(scope()).unwrap().len(), 2);
    }

    #[test]
    fn ownership_overlaps_detect_nested_claims_and_exclude_current_worker() {
        let (_dir, mut store) = store();
        for (worker, glob) in [
            ("worker-a", "crates/engine/**"),
            ("worker-b", "crates/core/**"),
        ] {
            store
                .set_ownership(scope(), &ownership_record(worker, &[glob]))
                .unwrap();
        }

        let requested = vec!["crates/engine/src/**".to_owned()];
        let overlaps = store.ownership_overlaps(scope(), &requested, None).unwrap();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(overlaps[0].label, WorkerLabel::new("worker-a"));
        assert_eq!(overlaps[0].owned_glob, "crates/engine/**");
        let excluded = store
            .ownership_overlaps(scope(), &requested, Some(&labeled_worker("worker-a").0))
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
    fn ownership_edit_overlaps_do_not_require_character_class_text() {
        let (_dir, mut store) = store();
        store
            .set_ownership(
                scope(),
                &ownership_record("worker-a", &["src/[[:digit:]abcdef]*.rs"]),
            )
            .unwrap();
        let overlaps = store
            .ownership_edit_overlaps(scope(), &[PathBuf::from("src/1.rs")], None)
            .unwrap();
        assert_eq!(overlaps.len(), 1);
    }

    #[test]
    fn ownership_edit_overlaps_normalize_required_literals_in_dot_globs() {
        let (_dir, mut store) = store();
        store
            .set_ownership(scope(), &ownership_record("worker-a", &["./**"]))
            .unwrap();
        let overlaps = store
            .ownership_edit_overlaps(scope(), &[PathBuf::from("src/Makefile")], None)
            .unwrap();
        assert_eq!(overlaps.len(), 1);
    }

    #[test]
    fn ownership_edit_overlaps_keep_literal_text_after_bracketed_paths() {
        let (_dir, mut store) = store();
        store
            .set_ownership(scope(), &ownership_record("worker-a", &["app/**/page.tsx"]))
            .unwrap();
        let overlaps = store
            .ownership_edit_overlaps(scope(), &[PathBuf::from("app/blog/[slug]/page.tsx")], None)
            .unwrap();
        assert_eq!(overlaps.len(), 1);
    }

    #[test]
    fn ownership_edit_overlaps_match_changed_files_to_other_workers() {
        let (_dir, mut store) = store();
        store
            .set_ownership(
                scope(),
                &ownership_record("worker-a", &["crates/engine/**"]),
            )
            .unwrap();
        let files = vec![PathBuf::from("crates/engine/src/context.rs")];
        let overlaps = store
            .ownership_edit_overlaps(scope(), &files, Some(&labeled_worker("worker-b").0))
            .unwrap();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(overlaps[0].label, WorkerLabel::new("worker-a"));
        assert_eq!(overlaps[0].owned_glob, "crates/engine/**");
        assert_eq!(overlaps[0].changed_file, "crates/engine/src/context.rs");
        let duplicated = vec![
            PathBuf::from("crates/engine/src/context.rs"),
            PathBuf::from("crates/engine/src/context.rs"),
        ];
        assert_eq!(
            store
                .ownership_edit_overlaps(scope(), &duplicated, None)
                .unwrap()
                .len(),
            1
        );
        let streamed = store
            .fold_ownership_edit_overlaps(scope(), &duplicated, None, 0usize, |count, _| count + 1)
            .unwrap();
        assert_eq!(streamed, 1);
        assert!(
            store
                .ownership_edit_overlaps(scope(), &[PathBuf::from("crates/core/src/lib.rs")], None,)
                .unwrap()
                .is_empty()
        );

        let (handoff_worker, handoff_label) = labeled_worker("worker-b");
        let handoff = HandoffRecord {
            worker: handoff_worker,
            summary: "edited engine".into(),
            changed_files: files,
            branch: None,
            verification_status: VerificationStatus::Ok,
            open_questions: vec![],
            updated_at: chrono::Utc::now(),
        };
        let overlaps = store
            .record_handoff_with_overlaps(scope(), &handoff, &handoff_label)
            .unwrap();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(store.handoffs(scope()).unwrap().len(), 1);
    }

    #[test]
    fn record_handoff_streams_atomic_edit_overlap_results() {
        let (_dir, mut store) = store();
        store
            .set_ownership(scope(), &ownership_record("worker-a", &["src/**"]))
            .unwrap();
        let (worker, label) = labeled_worker("worker-b");
        let handoff = HandoffRecord {
            worker,
            summary: "summary".into(),
            changed_files: vec![PathBuf::from("src/lib.rs")],
            branch: None,
            verification_status: VerificationStatus::Ok,
            open_questions: Vec::new(),
            updated_at: Utc::now(),
        };
        let rows = store
            .record_handoff_with_overlap_fold(scope(), &handoff, &label, 0usize, |rows, overlap| {
                assert_eq!(overlap.owned_glob, "src/**");
                rows + 1
            })
            .unwrap();
        assert_eq!(rows, 1);
        assert_eq!(store.handoffs(scope()).unwrap().len(), 1);
    }

    #[test]
    fn duplicate_claim_globs_produce_one_edit_overlap() {
        let (_dir, mut store) = store();
        store
            .set_ownership(
                scope(),
                &ownership_record("worker-a", &["src/**", "src/**"]),
            )
            .unwrap();
        let overlaps = store
            .ownership_edit_overlaps(scope(), &[PathBuf::from("src/lib.rs")], None)
            .unwrap();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(store.ownership(scope()).unwrap()[0].globs.len(), 1);
    }

    #[test]
    fn edit_overlap_prefix_filter_skips_unrelated_claim_payloads() {
        let (_dir, store) = store();
        let scope_key = scope().storage_key();
        let worker = labeled_worker("worker-a").0.to_string();
        store
            .connection
            .execute(
                "INSERT INTO ownership(
                    scope, worker, worker_label, worktree_path, branch, owned_globs_json,
                    owned_globs_preview, updated_at
                 ) VALUES (?1, ?2, 'worker-a', '/tmp/worktree', NULL, 'not-json', 'other', 0)",
                params![scope_key, worker],
            )
            .unwrap();
        store
            .connection
            .execute(
                "INSERT INTO ownership_glob_index(
                    scope, root_component, worker, glob_index, literal_prefix
                 ) VALUES (?1, 'src', ?2, 0, 'src/other')",
                params![scope_key, worker],
            )
            .unwrap();
        store
            .connection
            .execute(
                "INSERT INTO ownership_glob_values(scope, worker, glob_index, owned_glob)
                 VALUES (?1, ?2, 0, 'src/other')",
                params![scope_key, worker],
            )
            .unwrap();
        assert!(
            store
                .ownership_edit_overlaps(scope(), &[PathBuf::from("src/lib.rs")], None)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn ownership_edit_overlaps_resolve_parent_components_in_worktrees() {
        let (dir, mut store) = store();
        let worktree = dir.path().join("project");
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worktree: worktree.join("nested/.."),
                    ..ownership_record("worker-a", &["src/**"])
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

    #[test]
    fn ownership_edit_overlaps_relativize_sibling_worktree_paths() {
        let (_dir, mut store) = store();
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worktree: PathBuf::from("/tmp/worktree-a"),
                    ..ownership_record("worker-a", &["src/**"])
                },
            )
            .unwrap();
        let changed = PathBuf::from("/tmp/worktree-b/src/lib.rs");
        assert!(
            store
                .ownership_edit_overlaps(scope(), std::slice::from_ref(&changed), None)
                .unwrap()
                .is_empty()
        );
        let overlaps = store
            .ownership_edit_overlaps_with_worktree(
                scope(),
                &[changed],
                Path::new("/tmp/worktree-b"),
                None,
            )
            .unwrap();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(overlaps[0].owned_glob, "src/**");
    }

    #[test]
    fn ownership_edit_overlaps_include_owner_relative_nested_worktrees() {
        let (_dir, mut store) = store();
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worktree: PathBuf::from("/tmp/worktrees"),
                    ..ownership_record("worker-a", &["nested/src/**"])
                },
            )
            .unwrap();
        let overlaps = store
            .ownership_edit_overlaps_with_worktree(
                scope(),
                &[PathBuf::from("/tmp/worktrees/nested/src/lib.rs")],
                Path::new("/tmp/worktrees/nested"),
                None,
            )
            .unwrap();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(overlaps[0].owned_glob, "nested/src/**");
    }

    #[cfg(windows)]
    #[test]
    fn ownership_edit_overlaps_include_owner_relative_nested_windows_worktrees() {
        let (_dir, mut store) = store();
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worktree: PathBuf::from(r"C:\worktrees"),
                    ..ownership_record("worker-a", &["nested/src/**"])
                },
            )
            .unwrap();
        let overlaps = store
            .ownership_edit_overlaps_with_worktree(
                scope(),
                &[PathBuf::from(r"C:\worktrees\nested\src\lib.rs")],
                Path::new(r"C:\worktrees\nested"),
                None,
            )
            .unwrap();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(overlaps[0].owned_glob, "nested/src/**");
    }

    #[cfg(unix)]
    #[test]
    fn ownership_edit_overlaps_canonicalize_symlinked_editor_roots() {
        use std::os::unix::fs::symlink;

        let (dir, mut store) = store();
        let target = dir.path().join("target-worktree");
        std::fs::create_dir_all(target.join("src")).unwrap();
        let changed = target.join("src/lib.rs");
        std::fs::write(&changed, "fn lib() {}").unwrap();
        let link = dir.path().join("linked-worktree");
        symlink(&target, &link).unwrap();
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worktree: PathBuf::from("/tmp/owner-worktree"),
                    ..ownership_record("worker-a", &["src/**"])
                },
            )
            .unwrap();
        let overlaps = store
            .ownership_edit_overlaps_with_worktree(scope(), &[link.join("src/lib.rs")], &link, None)
            .unwrap();
        assert_eq!(overlaps.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn ownership_edit_overlaps_match_symlink_paths_and_targets() {
        use std::os::unix::fs::symlink;

        let (dir, mut store) = store();
        let owner_root = dir.path().join("owner");
        let target_root = dir.path().join("target");
        std::fs::create_dir_all(&owner_root).unwrap();
        std::fs::create_dir_all(&target_root).unwrap();
        let target = target_root.join("target.rs");
        std::fs::write(&target, "fn target() {}").unwrap();
        let link = owner_root.join("link.rs");
        symlink(&target, &link).unwrap();
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worktree: owner_root.clone(),
                    ..ownership_record("worker-a", &["link.rs"])
                },
            )
            .unwrap();
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worktree: target_root,
                    ..ownership_record("worker-b", &["target.rs"])
                },
            )
            .unwrap();

        let overlaps = store
            .ownership_edit_overlaps_with_worktree(scope(), &[link], &owner_root, None)
            .unwrap();
        let mut globs = overlaps
            .iter()
            .map(|overlap| overlap.owned_glob.as_str())
            .collect::<Vec<_>>();
        globs.sort_unstable();
        assert_eq!(globs, ["link.rs", "target.rs"]);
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
                    worktree: spelled_worktree,
                    ..ownership_record("worker-a", &["src/**"])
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
                    worktree: dir.path().to_path_buf(),
                    ..ownership_record("worker-a", &["./src/**"])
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
                &ownership_record("worker-a", &["crates/./engine/**"]),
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
            shared_text("legacy summary")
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
    fn version_one_workers_are_migrated_to_canonical_ids() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("context.sqlite3");
        {
            let connection = Connection::open(&database).unwrap();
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
                    CREATE TABLE ownership (
                        scope TEXT NOT NULL,
                        worker TEXT NOT NULL,
                        worktree_path TEXT,
                        branch TEXT,
                        owned_globs_json TEXT NOT NULL,
                        updated_at INTEGER NOT NULL,
                        PRIMARY KEY (scope, worker)
                    ) STRICT, WITHOUT ROWID;
                    CREATE TABLE context_events (
                        id INTEGER PRIMARY KEY,
                        scope TEXT NOT NULL,
                        kind TEXT NOT NULL,
                        key TEXT,
                        worker TEXT,
                        updated_at INTEGER NOT NULL
                    ) STRICT;
                    PRAGMA user_version = 1;",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO entries VALUES (?1, 'contract', 'value', 'worker-a', 1, 0)",
                    params![scope().storage_key()],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO ownership VALUES (?1, 'owner-a', '/tmp/worktree', NULL, '[]', 0)",
                    params![scope().storage_key()],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO context_events(scope, kind, key, worker, updated_at)
                     VALUES (?1, 'entry', 'contract', 'worker-a', 0)",
                    params![scope().storage_key()],
                )
                .unwrap();
        }
        let store = ContextStore::open(dir.path()).unwrap();
        let entry_worker = deterministic_worker_id(&WorkerLabel::new("worker-a"));
        let owner_worker = deterministic_worker_id(&WorkerLabel::new("owner-a"));
        assert_eq!(
            store
                .entry(scope(), "contract")
                .unwrap()
                .unwrap()
                .author_worker,
            Some(entry_worker)
        );
        let ownership = store.ownership(scope()).unwrap();
        assert_eq!(ownership[0].worker, owner_worker);
        assert_eq!(ownership[0].label, WorkerLabel::new("owner-a"));
        assert_eq!(
            store.updates_since(scope(), 0, 10).unwrap()[0].worker,
            Some(entry_worker)
        );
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
        assert_eq!(
            store.entry(scope(), "key").unwrap().unwrap().value.as_ref(),
            "one"
        );
        assert_eq!(
            store.entry(other, "key").unwrap().unwrap().value.as_ref(),
            "two"
        );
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
        assert_eq!(
            store.entry(scope(), "a").unwrap().unwrap().value.as_ref(),
            "one"
        );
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
        let (worker, label) = labeled_worker("worker-a");
        let ownership = OwnershipRecord {
            worker,
            label,
            worktree: PathBuf::from("/tmp/worktree"),
            branch: Some("worker-a".into()),
            globs: vec!["crates/engine/**".into()],
        };
        store.set_ownership(scope(), &ownership).unwrap();
        let loaded = store.ownership(scope()).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].worker, ownership.worker);
        assert_eq!(loaded[0].worktree, ownership.worktree);
        assert_eq!(loaded[0].globs, ownership.globs);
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
                let label = WorkerLabel::new(format!("writer-{writer}"));
                let worker = deterministic_worker_id(&label);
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
        let (worker, label) = labeled_worker("worker-a");
        let ownership = OwnershipRecord {
            worker,
            label,
            worktree: PathBuf::from(std::ffi::OsString::from_vec(vec![b'/', 0xff])),
            branch: None,
            globs: vec!["crates/**".into()],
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

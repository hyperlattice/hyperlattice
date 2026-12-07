use hl_core::{
    ContextEntry, ContextScope, ContextUpdate, ContextUpdateKind, HandoffRecord, OwnershipRecord,
    RunBrief, SharedContext, SharedText, VerificationStatus, WorkerId, WorkerLabel,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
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
const PREAMBLE_PROJECTION_PREVIEW_BYTES: usize = 4096;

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
                goal_preview TEXT NOT NULL DEFAULT '',
                constraints_json TEXT NOT NULL,
                constraints_preview_json TEXT NOT NULL DEFAULT '',
                verification_json TEXT NOT NULL,
                verification_preview_json TEXT NOT NULL DEFAULT '',
                updated_at INTEGER NOT NULL
            ) STRICT, WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS entries (
                scope TEXT NOT NULL,
                key TEXT NOT NULL,
                value TEXT NOT NULL,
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
                owned_globs_preview_json TEXT NOT NULL DEFAULT '',
                updated_at INTEGER NOT NULL,
                PRIMARY KEY (scope, worker)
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
                ON context_events(scope, id);
            CREATE TABLE IF NOT EXISTS context_migrations (
                name TEXT PRIMARY KEY,
                applied_at INTEGER NOT NULL
            ) STRICT, WITHOUT ROWID;",
        )?;
        ensure_handoff_summary_preview(&mut connection)?;
        ensure_projection_previews(&mut connection)?;
        connection.execute_batch(
            "CREATE INDEX IF NOT EXISTS handoffs_scope_preamble
                ON handoffs(scope, updated_at DESC, worker, verification_status, summary_preview);
            CREATE INDEX IF NOT EXISTS briefs_scope_preamble
                ON briefs(scope, goal_preview, constraints_preview_json, verification_preview_json);
            CREATE INDEX IF NOT EXISTS ownership_scope_preamble
                ON ownership(scope, worker, owned_globs_preview_json);",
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
        let constraints_preview_json =
            command_lines_preview(constraints, PREAMBLE_PROJECTION_PREVIEW_BYTES);
        let verification_json = serde_json::to_string(verification_commands)?;
        let verification_preview_json =
            command_lines_preview(verification_commands, PREAMBLE_PROJECTION_PREVIEW_BYTES);
        let goal_preview = byte_preview(goal, PREAMBLE_PROJECTION_PREVIEW_BYTES);
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO briefs(
                scope, goal, goal_preview, constraints_json, constraints_preview_json,
                verification_json, verification_preview_json, updated_at
             )
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(scope) DO UPDATE SET
                goal = excluded.goal,
                goal_preview = excluded.goal_preview,
                constraints_json = excluded.constraints_json,
                constraints_preview_json = excluded.constraints_preview_json,
                verification_json = excluded.verification_json,
                verification_preview_json = excluded.verification_preview_json,
                updated_at = excluded.updated_at",
            params![
                scope_key,
                goal,
                goal_preview,
                constraints_json,
                constraints_preview_json,
                verification_json,
                verification_preview_json,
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
        let constraints_json = constraints.map(serde_json::to_string).transpose()?;
        let constraints_preview_json = constraints
            .map(|commands| command_lines_preview(commands, PREAMBLE_PROJECTION_PREVIEW_BYTES));
        let verification_json = verification_commands
            .map(serde_json::to_string)
            .transpose()?;
        let verification_preview_json = verification_commands
            .map(|commands| command_lines_preview(commands, PREAMBLE_PROJECTION_PREVIEW_BYTES));
        let goal_preview = byte_preview(goal, PREAMBLE_PROJECTION_PREVIEW_BYTES);
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO briefs(
                scope, goal, goal_preview, constraints_json, constraints_preview_json,
                verification_json, verification_preview_json, updated_at
             )
             VALUES (
                ?1, ?2, ?3, COALESCE(?4, '[]'), COALESCE(?5, ''),
                COALESCE(?6, '[]'), COALESCE(?7, ''), ?8
             )
             ON CONFLICT(scope) DO UPDATE SET
                goal = excluded.goal,
                goal_preview = excluded.goal_preview,
                constraints_json = COALESCE(?4, briefs.constraints_json),
                constraints_preview_json = COALESCE(?5, briefs.constraints_preview_json),
                verification_json = COALESCE(?6, briefs.verification_json),
                verification_preview_json = COALESCE(?7, briefs.verification_preview_json),
                updated_at = excluded.updated_at",
            params![
                scope_key,
                goal,
                goal_preview,
                constraints_json,
                constraints_preview_json,
                verification_json,
                verification_preview_json,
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
        transaction.commit()?;
        let constraints: Vec<String> = serde_json::from_str(&constraints_json)?;
        let verification_commands: Vec<String> = serde_json::from_str(&verification_json)?;
        Ok(RunBrief {
            goal: shared_text(&goal),
            constraints: shared_texts(&constraints),
            verification_commands: shared_texts(&verification_commands),
            updated_at: Some(time(updated_at)),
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
                let constraints: Vec<String> = serde_json::from_str(&constraints_json)?;
                let verification_commands: Vec<String> = serde_json::from_str(&verification_json)?;
                Ok(RunBrief {
                    goal: shared_text(&goal),
                    constraints: shared_texts(&constraints),
                    verification_commands: shared_texts(&verification_commands),
                    updated_at: Some(time(updated_at)),
                })
            })
            .transpose()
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
                "INSERT INTO entries(scope, key, value, author_worker, version, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 1, ?5)
                 ON CONFLICT(scope, key) DO UPDATE SET
                    value = excluded.value,
                    author_worker = excluded.author_worker,
                    version = entries.version + 1,
                    updated_at = excluded.updated_at
                 RETURNING version",
            )?
            .query_row(params![scope_key, key, value, author, now], |row| {
                row.get::<_, i64>(0)
            })? as u64;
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
                "INSERT INTO entries(scope, key, value, author_worker, version, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 1, ?5)
                 ON CONFLICT(scope, key) DO UPDATE SET
                    value = excluded.value,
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
                upsert.execute(params![scope_key, key, value, author, now])?;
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
        let transaction = self.connection.transaction()?;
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
        Ok(())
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

    pub fn set_ownership(
        &mut self,
        scope: ContextScope,
        ownership: &OwnershipRecord,
    ) -> Result<()> {
        if ownership.worker.0.is_nil() {
            return Err(invalid("ownership worker cannot be the nil UUID"));
        }
        if ownership.label.0.trim().is_empty() {
            return Err(invalid("ownership worker label cannot be empty"));
        }
        let scope_key = scope.storage_key();
        let now = now_ms();
        let globs_json = serde_json::to_string(&ownership.globs)?;
        let globs_preview_json =
            joined_preview(&ownership.globs, PREAMBLE_PROJECTION_PREVIEW_BYTES);
        let worker = ownership.worker.to_string();
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO ownership(
                scope, worker, worker_label, worktree_path, branch, owned_globs_json,
                owned_globs_preview_json, updated_at
             )
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(scope, worker) DO UPDATE SET
                worker_label = excluded.worker_label,
                worktree_path = excluded.worktree_path,
                branch = excluded.branch,
                owned_globs_json = excluded.owned_globs_json,
                owned_globs_preview_json = excluded.owned_globs_preview_json,
                updated_at = excluded.updated_at",
            params![
                scope_key,
                worker,
                ownership.label.to_string(),
                ownership.worktree.to_string_lossy().into_owned(),
                ownership.branch.as_deref(),
                globs_json,
                globs_preview_json,
                now
            ],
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
        Ok(())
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

    fn preamble_brief(&self, scope: ContextScope) -> Result<Option<PreambleBrief>> {
        self.connection
            .prepare_cached(
                "SELECT goal_preview, constraints_preview_json, verification_preview_json
                 FROM briefs INDEXED BY briefs_scope_preamble
                 WHERE scope = ?1",
            )?
            .query_row(params![scope.storage_key()], |row| {
                Ok(PreambleBrief {
                    goal: row.get(0)?,
                    constraints: row.get(1)?,
                    verification_commands: row.get(2)?,
                })
            })
            .optional()
            .map_err(Into::into)
    }

    fn handoff_previews(
        &self,
        scope: ContextScope,
        limit: usize,
    ) -> Result<Vec<(String, VerificationStatus, String)>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT worker_label, verification_status, summary_preview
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
            ))
        })?;
        rows.map(|row| {
            let (worker, status, summary) = row?;
            Ok((worker, parse_status(&status)?, inline_text(&summary)))
        })
        .collect()
    }

    fn render_full_brief(&self, scope: ContextScope, output: &mut BoundedOutput) -> Result<()> {
        let scope_key = scope.storage_key();
        let Some(goal) = self
            .connection
            .prepare_cached("SELECT substr(goal, 1, ?2) FROM briefs WHERE scope = ?1")?
            .query_row(params![scope_key, output.max_bytes as i64], |row| {
                row.get::<_, String>(0)
            })
            .optional()?
        else {
            return Ok(());
        };
        output.push("Goal: ");
        output.push(&goal);
        output.push("\n");
        if !output.is_open() {
            return Ok(());
        }

        let constraints_json: String = self
            .connection
            .prepare_cached("SELECT constraints_json FROM briefs WHERE scope = ?1")?
            .query_row(params![scope_key], |row| row.get(0))?;
        let constraints: Vec<String> = serde_json::from_str(&constraints_json)?;
        if !constraints.is_empty() {
            output.push("Constraints:\n");
            for constraint in &constraints {
                output.push("- ");
                output.push(constraint);
                output.push("\n");
                if !output.is_open() {
                    return Ok(());
                }
            }
        }

        let verification_json: String = self
            .connection
            .prepare_cached("SELECT verification_json FROM briefs WHERE scope = ?1")?
            .query_row(params![scope_key], |row| row.get(0))?;
        let verification_commands: Vec<String> = serde_json::from_str(&verification_json)?;
        if !verification_commands.is_empty() {
            output.push("Verification commands:\n");
            for command in &verification_commands {
                output.push("- ");
                output.push(command);
                output.push("\n");
                if !output.is_open() {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    pub fn render_preamble(&self, scope: ContextScope, max_bytes: usize) -> Result<String> {
        let mut output = BoundedOutput::new(max_bytes);
        output.push("# Shared context\n");
        output.push(&format!("Scope: {scope}\n"));
        let use_previews = max_bytes <= PREAMBLE_PROJECTION_PREVIEW_BYTES;
        if output.is_open() {
            if use_previews {
                if let Some(brief) = self.preamble_brief(scope)? {
                    output.push(&format!("Goal: {}\n", brief.goal));
                    if !brief.constraints.is_empty() {
                        output.push("Constraints:\n");
                        output.push(&brief.constraints);
                    }
                    if !brief.verification_commands.is_empty() {
                        output.push("Verification commands:\n");
                        output.push(&brief.verification_commands);
                    }
                }
            } else {
                self.render_full_brief(scope, &mut output)?;
            }
        }
        if use_previews {
            let mut statement = self.connection.prepare_cached(
                "SELECT worker_label, owned_globs_preview_json
                 FROM ownership INDEXED BY ownership_scope_preamble
                 WHERE scope = ?1
                 ORDER BY worker",
            )?;
            let mut rows = statement.query(params![scope.storage_key()])?;
            let mut wrote_ownership_header = false;
            while output.is_open() {
                let Some(row) = rows.next()? else {
                    break;
                };
                let worker = row.get::<_, String>(0)?;
                let globs = row.get::<_, String>(1)?;
                if !wrote_ownership_header {
                    output.push("Owned paths:\n");
                    wrote_ownership_header = true;
                }
                output.push(&format!("- {worker}: {globs}\n"));
            }
        } else {
            let mut statement = self.connection.prepare_cached(
                "SELECT worker_label, owned_globs_json
                 FROM ownership
                 WHERE scope = ?1
                 ORDER BY worker",
            )?;
            let mut rows = statement.query(params![scope.storage_key()])?;
            let mut wrote_ownership_header = false;
            while output.is_open() {
                let Some(row) = rows.next()? else {
                    break;
                };
                let worker = row.get::<_, String>(0)?;
                let globs_json = row.get::<_, String>(1)?;
                let globs: Vec<String> = serde_json::from_str(&globs_json)?;
                if !wrote_ownership_header {
                    output.push("Owned paths:\n");
                    wrote_ownership_header = true;
                }
                output.push(&format!("- {worker}: "));
                for (index, glob) in globs.iter().enumerate() {
                    if index != 0 {
                        output.push(", ");
                    }
                    output.push(glob);
                }
                output.push("\n");
            }
        }
        if output.is_open() {
            let handoffs = self.handoff_previews(scope, PREAMBLE_HANDOFF_LIMIT)?;
            if !handoffs.is_empty() {
                output.push("Recent handoffs:\n");
                for (worker, status, summary) in handoffs {
                    output.push(&format!(
                        "- {worker} [{}]: {summary}\n",
                        status_name(status)
                    ));
                }
            }
        }
        if output.is_open() {
            let scope_selection = match scope {
                ContextScope::Run(run) => format!("--run {run}"),
                ContextScope::Project(project) => format!("--project {project}"),
            };
            output.push(&format!(
                "Context keys (fetch values on demand with `hyperlattice context get <key> {scope_selection}`):\n"
            ));
            let mut statement = self
                .connection
                .prepare_cached("SELECT key, version FROM entries WHERE scope = ?1 ORDER BY key")?;
            let mut rows = statement.query(params![scope.storage_key()])?;
            while output.is_open() {
                let Some(row) = rows.next()? else {
                    break;
                };
                let key = row.get_ref(0)?.as_str()?;
                let version = row.get_ref(1)?.as_i64()?;
                output.push(&format!("- {key} (v{version})\n"));
            }
        }
        Ok(output.finish())
    }
}

struct PreambleBrief {
    goal: String,
    constraints: String,
    verification_commands: String,
}

fn byte_preview(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn command_lines_preview(commands: &[String], max_bytes: usize) -> String {
    let mut rendered = String::new();
    for command in commands {
        rendered.push_str("- ");
        rendered.push_str(command);
        rendered.push('\n');
        if rendered.len() >= max_bytes {
            break;
        }
    }
    byte_preview(&rendered, max_bytes)
}

fn joined_preview<S: AsRef<str>>(values: &[S], max_bytes: usize) -> String {
    let mut rendered = String::new();
    for (index, value) in values.iter().enumerate() {
        if index != 0 {
            rendered.push_str(", ");
        }
        rendered.push_str(value.as_ref());
        if rendered.len() >= max_bytes {
            break;
        }
    }
    byte_preview(&rendered, max_bytes)
}

fn migration_applied(connection: &Connection, name: &str) -> Result<bool> {
    Ok(connection
        .prepare_cached("SELECT 1 FROM context_migrations WHERE name = ?1")?
        .query_row(params![name], |_| Ok(()))
        .optional()?
        .is_some())
}

fn projection_column_exists(
    transaction: &Transaction<'_>,
    table: &str,
    column: &str,
) -> Result<bool> {
    let mut statement = transaction.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        if row.get::<_, String>(1)? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

fn ensure_projection_previews(connection: &mut Connection) -> Result<()> {
    const MIGRATION: &str = "preamble_projection_previews_v2";
    if migration_applied(connection, MIGRATION)? {
        return Ok(());
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for (table, column, definition) in [
        ("briefs", "goal_preview", "TEXT NOT NULL DEFAULT ''"),
        (
            "briefs",
            "constraints_preview_json",
            "TEXT NOT NULL DEFAULT ''",
        ),
        (
            "briefs",
            "verification_preview_json",
            "TEXT NOT NULL DEFAULT ''",
        ),
        (
            "ownership",
            "owned_globs_preview_json",
            "TEXT NOT NULL DEFAULT ''",
        ),
    ] {
        if !projection_column_exists(&transaction, table, column)? {
            transaction.execute_batch(&format!(
                "ALTER TABLE {table} ADD COLUMN {column} {definition}"
            ))?;
        }
    }

    let briefs = {
        let mut statement = transaction
            .prepare("SELECT scope, goal, constraints_json, verification_json FROM briefs")?;
        let mut rows = statement.query([])?;
        let mut rows_out = Vec::new();
        while let Some(row) = rows.next()? {
            let constraints: Vec<String> = serde_json::from_str(&row.get::<_, String>(2)?)?;
            let verification: Vec<String> = serde_json::from_str(&row.get::<_, String>(3)?)?;
            rows_out.push((
                row.get::<_, String>(0)?,
                byte_preview(&row.get::<_, String>(1)?, PREAMBLE_PROJECTION_PREVIEW_BYTES),
                command_lines_preview(&constraints, PREAMBLE_PROJECTION_PREVIEW_BYTES),
                command_lines_preview(&verification, PREAMBLE_PROJECTION_PREVIEW_BYTES),
            ));
        }
        rows_out
    };
    {
        let mut update = transaction.prepare(
            "UPDATE briefs
             SET goal_preview = ?2,
                 constraints_preview_json = ?3,
                 verification_preview_json = ?4
             WHERE scope = ?1",
        )?;
        for (scope, goal, constraints, verification) in briefs {
            update.execute(params![scope, goal, constraints, verification])?;
        }
    }

    let ownership_rows = {
        let mut statement =
            transaction.prepare("SELECT scope, worker, owned_globs_json FROM ownership")?;
        let mut rows = statement.query([])?;
        let mut rows_out = Vec::new();
        while let Some(row) = rows.next()? {
            let globs: Vec<String> = serde_json::from_str(&row.get::<_, String>(2)?)?;
            rows_out.push((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                joined_preview(&globs, PREAMBLE_PROJECTION_PREVIEW_BYTES),
            ));
        }
        rows_out
    };
    {
        let mut update = transaction.prepare(
            "UPDATE ownership SET owned_globs_preview_json = ?3
             WHERE scope = ?1 AND worker = ?2",
        )?;
        for (scope, worker, preview) in ownership_rows {
            update.execute(params![scope, worker, preview])?;
        }
    }
    transaction.execute(
        "INSERT OR IGNORE INTO context_migrations(name, applied_at) VALUES (?1, ?2)",
        params![MIGRATION, now_ms()],
    )?;
    transaction.commit()?;
    Ok(())
}

fn ensure_handoff_summary_preview(connection: &mut Connection) -> Result<()> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = transaction.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version >= 1 {
        transaction.commit()?;
        return Ok(());
    }

    let mut statement = transaction.prepare("PRAGMA table_info(handoffs)")?;
    let mut rows = statement.query([])?;
    let mut exists = false;
    while let Some(row) = rows.next()? {
        if row.get::<_, String>(1)? == "summary_preview" {
            exists = true;
            break;
        }
    }
    drop(rows);
    drop(statement);
    if !exists {
        transaction.execute_batch(
            "ALTER TABLE handoffs ADD COLUMN summary_preview TEXT NOT NULL DEFAULT '';",
        )?;
    }
    let mut statement = transaction.prepare("PRAGMA table_info(handoffs)")?;
    let mut rows = statement.query([])?;
    let mut has_worker_label = false;
    while let Some(row) = rows.next()? {
        if row.get::<_, String>(1)? == "worker_label" {
            has_worker_label = true;
            break;
        }
    }
    drop(rows);
    drop(statement);
    if !has_worker_label {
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
    transaction.pragma_update(None, "user_version", 1)?;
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
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn handoff_preview(summary: &str) -> String {
    inline_text(&summary.chars().take(160).collect::<String>())
}

struct BoundedOutput {
    output: String,
    max_bytes: usize,
    truncated: bool,
}

impl BoundedOutput {
    fn new(max_bytes: usize) -> Self {
        Self {
            output: String::with_capacity(max_bytes.min(4096)),
            max_bytes,
            truncated: max_bytes == 0,
        }
    }

    fn is_open(&self) -> bool {
        !self.truncated && self.output.len() < self.max_bytes
    }

    fn push(&mut self, text: &str) {
        if !self.is_open() {
            return;
        }
        let remaining = self.max_bytes - self.output.len();
        if text.len() <= remaining {
            self.output.push_str(text);
        } else {
            let mut end = remaining;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            self.output.push_str(&text[..end]);
            self.truncated = true;
        }
    }

    fn finish(self) -> String {
        self.output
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
    }

    #[test]
    fn preamble_is_bounded_and_omits_values() {
        let (_dir, mut store) = store();
        store
            .set_brief(scope(), "goal", &[], &["verify".to_owned()])
            .unwrap();
        store
            .set_entry(scope(), "secret-contract", "do-not-inject", None)
            .unwrap();
        let preamble = store.render_preamble(scope(), 240).unwrap();
        assert!(preamble.len() <= 240);
        assert!(preamble.contains("Goal: goal"));
        assert!(!preamble.contains("do-not-inject"));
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
    fn preamble_projections_render_the_same_bytes_as_full_records() {
        let (_dir, mut store) = store();
        let scope = scope();
        let constraints: Vec<String> = (0..100)
            .map(|index| format!("constraint-{index:03}-padding"))
            .collect();
        let verification: Vec<String> = (0..100)
            .map(|index| format!("verify-{index:03}-padding"))
            .collect();
        store
            .set_brief(scope, "exact goal", &constraints, &verification)
            .unwrap();
        let globs: Vec<String> = (0..400)
            .map(|index| format!("src/area-{index:03}/**"))
            .collect();
        store
            .set_ownership(
                scope,
                &OwnershipRecord {
                    worker: deterministic_worker_id(&WorkerLabel::new("worker-a")),
                    label: WorkerLabel::new("worker-a"),
                    worktree: PathBuf::from("/tmp/worktree"),
                    branch: None,
                    globs: shared_texts(&globs),
                },
            )
            .unwrap();

        let mut expected = format!("# Shared context\nScope: {scope}\nGoal: exact goal\n");
        expected.push_str("Constraints:\n");
        for constraint in &constraints {
            expected.push_str(&format!("- {constraint}\n"));
        }
        expected.push_str("Verification commands:\n");
        for command in &verification {
            expected.push_str(&format!("- {command}\n"));
        }
        expected.push_str("Owned paths:\n");
        expected.push_str(&format!("- worker-a: {}\n", globs.join(", ")));
        assert!(expected.len() > 8192);

        for max_bytes in [4096, 8192] {
            let preamble = store.render_preamble(scope, max_bytes).unwrap();
            assert_eq!(preamble.len(), max_bytes);
            assert!(
                expected.starts_with(&preamble),
                "rendered preamble diverged from full-record output"
            );
        }
    }

    #[test]
    fn merge_brief_without_optional_sections_omits_empty_preamble_sections() {
        let (_dir, mut store) = store();
        let scope = scope();
        let brief = store.merge_brief(scope, "goal only", None, None).unwrap();
        assert!(brief.constraints.is_empty());
        assert!(brief.verification_commands.is_empty());
        let preamble = store.render_preamble(scope, 4096).unwrap();
        assert!(!preamble.contains("Constraints:"), "{preamble}");
        assert!(!preamble.contains("Verification commands:"), "{preamble}");
        assert!(!preamble.contains("[]"), "{preamble}");
    }

    #[test]
    fn utf8_budget_cut_stops_rendering_instead_of_splicing_sections() {
        let (_dir, mut store) = store();
        let scope = scope();
        store
            .set_brief(
                scope,
                "goal",
                &["constraint-é".to_owned()],
                &["verify".to_owned()],
            )
            .unwrap();

        let full = store.render_preamble(scope, 8192).unwrap();
        let multibyte_start = full
            .char_indices()
            .find(|(_, character)| !character.is_ascii())
            .map(|(index, _)| index)
            .unwrap();
        let max_bytes = multibyte_start + 1;
        let preamble = store.render_preamble(scope, max_bytes).unwrap();
        assert_eq!(preamble, full[..multibyte_start]);
        assert!(!preamble.contains("Verification commands:"), "{preamble}");
    }

    #[test]
    fn filled_larger_preamble_does_not_decode_unused_ownership_rows() {
        let (_dir, mut store) = store();
        let scope = scope();
        store
            .set_brief(scope, &"goal-padding".repeat(1000), &[], &[])
            .unwrap();
        store
            .connection
            .execute(
                "INSERT INTO ownership(
                    scope, worker, worker_label, worktree_path, branch, owned_globs_json,
                    owned_globs_preview_json, updated_at
                 ) VALUES (?1, '00000000-0000-0000-0000-000000000001', 'worker-a', '/tmp/worktree', NULL, 'not-json', '', 1)",
                params![scope.storage_key()],
            )
            .unwrap();

        let preamble = store.render_preamble(scope, 8192).unwrap();
        assert!(preamble.len() <= 8192);
        assert!(preamble.starts_with("# Shared context\n"));
    }

    #[test]
    fn preamble_previews_preserve_repeated_spaces() {
        let (_dir, mut store) = store();
        store
            .set_brief(
                scope(),
                "exact whitespace",
                &[],
                &["printf 'a  b'".to_owned()],
            )
            .unwrap();
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worker: deterministic_worker_id(&WorkerLabel::new("worker-a")),
                    label: WorkerLabel::new("worker-a"),
                    worktree: PathBuf::from("/tmp/worktree"),
                    branch: None,
                    globs: vec!["src/two  spaces/**".into()],
                },
            )
            .unwrap();
        let preamble = store.render_preamble(scope(), 4096).unwrap();
        assert!(preamble.contains("printf 'a  b'"), "{preamble}");
        assert!(preamble.contains("src/two  spaces/**"), "{preamble}");
    }

    #[test]
    fn existing_briefs_and_ownership_are_migrated_for_preamble_previews() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("context.sqlite3");
        {
            let connection = Connection::open(&database).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE briefs (
                        scope TEXT PRIMARY KEY,
                        goal TEXT NOT NULL,
                        constraints_json TEXT NOT NULL,
                        verification_json TEXT NOT NULL,
                        updated_at INTEGER NOT NULL
                    ) STRICT, WITHOUT ROWID;
                    CREATE TABLE ownership (
                        scope TEXT NOT NULL,
                        worker TEXT NOT NULL,
                        worker_label TEXT NOT NULL,
                        worktree_path TEXT NOT NULL,
                        branch TEXT,
                        owned_globs_json TEXT NOT NULL,
                        updated_at INTEGER NOT NULL,
                        PRIMARY KEY (scope, worker)
                    ) STRICT, WITHOUT ROWID;",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO briefs(scope, goal, constraints_json, verification_json, updated_at)
                     VALUES (?1, 'legacy goal', '[\"legacy constraint\"]', '[\"legacy verify\"]', 1)",
                    params![scope().storage_key()],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO ownership(scope, worker, worker_label, worktree_path, branch, owned_globs_json, updated_at)
                     VALUES (?1, '00000000-0000-0000-0000-000000000001', 'legacy-worker', '/tmp/worktree', NULL, '[\"legacy/**\"]', 1)",
                    params![scope().storage_key()],
                )
                .unwrap();
        }
        let store = ContextStore::open(dir.path()).unwrap();
        let preamble = store.render_preamble(scope(), 4096).unwrap();
        assert!(preamble.contains("legacy goal"), "{preamble}");
        assert!(preamble.contains("legacy constraint"), "{preamble}");
        assert!(preamble.contains("legacy verify"), "{preamble}");
        assert!(preamble.contains("legacy-worker: legacy/**"), "{preamble}");
        assert_eq!(
            store.brief(scope()).unwrap().unwrap().goal.as_ref(),
            "legacy goal"
        );
        assert_eq!(
            store.ownership(scope()).unwrap()[0].globs[0].as_ref(),
            "legacy/**"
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

    #[test]
    fn invalid_keys_are_rejected() {
        let (_dir, mut store) = store();
        assert!(store.set_entry(scope(), "", "value", None).is_err());
        assert!(store.set_entry(scope(), "bad\nkey", "value", None).is_err());
    }
}

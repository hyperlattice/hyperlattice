use chrono::{DateTime, Utc};
use hl_core::{
    ContextUpdate, ContextUpdateKind, HandoffRecord, OrchestrationRunId, OwnershipRecord,
    OwnershipSummary, ProjectId, RunBrief, SharedContextEntry, SharedContextEntrySummary,
    VerificationStatus,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::error::Error;
use std::fmt;
use std::path::{Path, PathBuf};

pub const CONTEXT_DB_FILE: &str = "context.sqlite3";
pub const DEFAULT_PREAMBLE_BYTES: usize = 4096;
const PREAMBLE_ENTRY_LIMIT: usize = 48;
const PREAMBLE_HANDOFF_LIMIT: usize = 8;

#[derive(Debug)]
pub enum ContextError {
    Sqlite(rusqlite::Error),
    Json(serde_json::Error),
    Io(std::io::Error),
    RunNotFound(OrchestrationRunId),
    InvalidInput(String),
}

impl fmt::Display for ContextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sqlite(error) => write!(f, "shared context database error: {error}"),
            Self::Json(error) => write!(f, "shared context serialization error: {error}"),
            Self::Io(error) => write!(f, "shared context file error: {error}"),
            Self::RunNotFound(run) => write!(f, "no orchestration run matches {run}"),
            Self::InvalidInput(message) => f.write_str(message),
        }
    }
}

impl Error for ContextError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Sqlite(error) => Some(error),
            Self::Json(error) => Some(error),
            Self::Io(error) => Some(error),
            Self::RunNotFound(_) | Self::InvalidInput(_) => None,
        }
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

impl From<std::io::Error> for ContextError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

pub type Result<T> = std::result::Result<T, ContextError>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunInfo {
    pub id: OrchestrationRunId,
    pub project: Option<ProjectId>,
    pub name: String,
    pub brief: RunBrief,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Default)]
pub struct OwnershipPatch {
    pub worktree_path: Option<Option<String>>,
    pub branch: Option<Option<String>>,
    pub globs: Option<Vec<String>>,
}

struct PreambleBrief {
    name: String,
    goal: String,
    constraints: String,
    verification_commands: Vec<String>,
}

pub struct ContextStore {
    connection: Connection,
    path: PathBuf,
}

impl ContextStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        secure_database_file(&path)?;
        let mut connection = Connection::open(&path)?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "synchronous", "NORMAL")?;
        connection.pragma_update(None, "foreign_keys", "ON")?;
        connection.pragma_update(None, "busy_timeout", 5_000)?;
        connection.pragma_update(None, "cache_size", -128)?;
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS runs (
                run_id TEXT PRIMARY KEY,
                project_id TEXT,
                name TEXT NOT NULL DEFAULT '',
                goal TEXT NOT NULL DEFAULT '',
                constraints TEXT NOT NULL DEFAULT '',
                verification_commands TEXT NOT NULL DEFAULT '[]',
                goal_preview TEXT NOT NULL DEFAULT '',
                constraints_preview TEXT NOT NULL DEFAULT '',
                verification_preview TEXT NOT NULL DEFAULT '[]',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS context_entries (
                run_id TEXT NOT NULL REFERENCES runs(run_id) ON DELETE CASCADE,
                key TEXT NOT NULL,
                value TEXT NOT NULL,
                value_preview TEXT NOT NULL,
                author_worker TEXT,
                version INTEGER NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (run_id, key)
            );
            CREATE TABLE IF NOT EXISTS handoffs (
                run_id TEXT NOT NULL REFERENCES runs(run_id) ON DELETE CASCADE,
                worker TEXT NOT NULL,
                summary TEXT NOT NULL,
                summary_preview TEXT NOT NULL,
                changed_files TEXT NOT NULL,
                branch TEXT,
                verification_status TEXT NOT NULL,
                open_questions TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (run_id, worker)
            );
            CREATE TABLE IF NOT EXISTS ownership (
                run_id TEXT NOT NULL REFERENCES runs(run_id) ON DELETE CASCADE,
                worker TEXT NOT NULL,
                worktree_path TEXT,
                branch TEXT,
                globs TEXT NOT NULL,
                globs_preview TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (run_id, worker)
            );
            CREATE TABLE IF NOT EXISTS context_migrations (
                name TEXT PRIMARY KEY,
                completed_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS context_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                run_id TEXT NOT NULL REFERENCES runs(run_id) ON DELETE CASCADE,
                kind TEXT NOT NULL,
                subject TEXT,
                worker TEXT,
                created_at TEXT NOT NULL
            );
            PRAGMA user_version = 3;",
        )?;
        migrate_column(
            &connection,
            "context_entries",
            "value_preview",
            "ALTER TABLE context_entries ADD COLUMN value_preview TEXT NOT NULL DEFAULT ''",
            "UPDATE context_entries SET value_preview = substr(value, 1, 120) WHERE value_preview = ''",
        )?;
        migrate_column(
            &connection,
            "handoffs",
            "summary_preview",
            "ALTER TABLE handoffs ADD COLUMN summary_preview TEXT NOT NULL DEFAULT ''",
            "UPDATE handoffs SET summary_preview = substr(summary, 1, 160) WHERE summary_preview = ''",
        )?;
        ensure_ownership_preview_migration(&mut connection)?;
        ensure_brief_preview_migration(&mut connection)?;
        connection.execute_batch(
            "CREATE INDEX IF NOT EXISTS context_events_run_sequence
                ON context_events(run_id, id);
            CREATE INDEX IF NOT EXISTS runs_brief_preview
                ON runs(run_id, goal_preview, constraints_preview, verification_preview);
            CREATE INDEX IF NOT EXISTS context_entries_run_preamble
                ON context_entries(run_id, updated_at DESC, key, value_preview, author_worker, version);
            CREATE INDEX IF NOT EXISTS context_entries_run_summary
                ON context_entries(run_id, key, value_preview, author_worker, version, updated_at);
            CREATE INDEX IF NOT EXISTS handoffs_run_preamble
                ON handoffs(run_id, updated_at DESC, worker, verification_status, summary_preview);
            CREATE INDEX IF NOT EXISTS ownership_run_preview
                ON ownership(run_id, worker, globs_preview, branch);
            CREATE INDEX IF NOT EXISTS ownership_run_summary
                ON ownership(run_id, worker, worktree_path, branch, globs_preview, updated_at);",
        )?;
        Ok(Self { connection, path })
    }

    pub fn open_data_dir(data: impl AsRef<Path>) -> Result<Self> {
        Self::open(data.as_ref().join(CONTEXT_DB_FILE))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn create_run(
        &mut self,
        name: Option<&str>,
        goal: Option<&str>,
        project: Option<ProjectId>,
    ) -> Result<OrchestrationRunId> {
        let run = OrchestrationRunId::random();
        let now = Utc::now();
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO runs (
                run_id, project_id, name, goal, constraints, verification_commands,
                goal_preview, constraints_preview, verification_preview,
                created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, '', '[]', ?5, '', '[]', ?6, ?6)",
            params![
                run.to_string(),
                project.map(|project| project.to_string()),
                name.unwrap_or_default(),
                goal.unwrap_or_default(),
                goal.map(|goal| first_line(goal, 240)).unwrap_or_default(),
                now.to_rfc3339(),
            ],
        )?;
        write_event(&transaction, run, ContextUpdateKind::RunCreated, None, None)?;
        transaction.commit()?;
        Ok(run)
    }

    pub fn run(&self, run: OrchestrationRunId) -> Result<Option<RunInfo>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT project_id, name, goal, constraints, verification_commands, created_at, updated_at
             FROM runs WHERE run_id = ?1",
        )?;
        statement
            .query_row(params![run.to_string()], |row| {
                let project: Option<String> = row.get(0)?;
                let verify_json: String = row.get(4)?;
                let created: String = row.get(5)?;
                let updated: String = row.get(6)?;
                Ok((
                    project,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    verify_json,
                    created,
                    updated,
                ))
            })
            .optional()?
            .map(
                |(project, name, goal, constraints, verify_json, created, updated)| {
                    let project = project
                        .map(|project| project.parse::<ProjectId>())
                        .transpose()
                        .map_err(|error| {
                            ContextError::InvalidInput(format!(
                                "invalid project id in context store: {error}"
                            ))
                        })?;
                    let verification_commands = serde_json::from_str(&verify_json)?;
                    Ok(RunInfo {
                        id: run,
                        project,
                        name,
                        brief: RunBrief {
                            goal,
                            constraints,
                            verification_commands,
                            updated_at: parse_time(&updated)?,
                        },
                        created_at: parse_time(&created)?,
                    })
                },
            )
            .transpose()
    }

    pub fn set_brief(
        &mut self,
        run: OrchestrationRunId,
        brief: &RunBrief,
    ) -> Result<ContextUpdate> {
        self.ensure_run(run)?;
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "UPDATE runs SET
                goal = ?2,
                constraints = ?3,
                verification_commands = ?4,
                goal_preview = ?5,
                constraints_preview = ?6,
                verification_preview = ?7,
                updated_at = ?8
             WHERE run_id = ?1",
            params![
                run.to_string(),
                brief.goal,
                brief.constraints,
                serde_json::to_string(&brief.verification_commands)?,
                first_line(&brief.goal, 240),
                first_line(&brief.constraints, 240),
                serde_json::to_string(&commands_preview(&brief.verification_commands))?,
                brief.updated_at.to_rfc3339(),
            ],
        )?;
        let update = write_event(&transaction, run, ContextUpdateKind::Brief, None, None)?;
        transaction.commit()?;
        Ok(update)
    }

    pub fn brief(&self, run: OrchestrationRunId) -> Result<Option<RunBrief>> {
        Ok(self.run(run)?.map(|info| info.brief))
    }

    pub fn update_brief(
        &mut self,
        run: OrchestrationRunId,
        goal: Option<&str>,
        constraints: Option<&str>,
        verification_commands: Option<&[String]>,
    ) -> Result<(RunBrief, ContextUpdate)> {
        self.ensure_run(run)?;
        let verification_commands_json = verification_commands
            .map(serde_json::to_string)
            .transpose()?;
        let verification_preview = verification_commands
            .map(|commands| serde_json::to_string(&commands_preview(commands)))
            .transpose()?;
        let updated_at = Utc::now();
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "UPDATE runs SET
                goal = COALESCE(?2, goal),
                constraints = COALESCE(?3, constraints),
                verification_commands = COALESCE(?4, verification_commands),
                goal_preview = COALESCE(?6, goal_preview),
                constraints_preview = COALESCE(?7, constraints_preview),
                verification_preview = COALESCE(?8, verification_preview),
                updated_at = ?5
             WHERE run_id = ?1",
            params![
                run.to_string(),
                goal,
                constraints,
                verification_commands_json,
                updated_at.to_rfc3339(),
                goal.map(|goal| first_line(goal, 240)),
                constraints.map(|constraints| first_line(constraints, 240)),
                verification_preview,
            ],
        )?;
        let update = write_event(&transaction, run, ContextUpdateKind::Brief, None, None)?;
        transaction.commit()?;
        let brief = self.brief(run)?.ok_or(ContextError::RunNotFound(run))?;
        Ok((brief, update))
    }

    pub fn set_entry(
        &mut self,
        run: OrchestrationRunId,
        key: &str,
        value: &str,
        author_worker: Option<&str>,
    ) -> Result<(SharedContextEntry, ContextUpdate)> {
        validate_key(key)?;
        self.ensure_run(run)?;
        let now = Utc::now();
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO context_entries (run_id, key, value, value_preview, author_worker, version, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6)
             ON CONFLICT(run_id, key) DO UPDATE SET
                value = excluded.value,
                value_preview = excluded.value_preview,
                author_worker = excluded.author_worker,
                version = context_entries.version + 1,
                updated_at = excluded.updated_at",
            params![
                run.to_string(),
                key,
                value,
                preview(value, 120),
                author_worker,
                now.to_rfc3339()
            ],
        )?;
        let version = transaction.query_row(
            "SELECT version FROM context_entries WHERE run_id = ?1 AND key = ?2",
            params![run.to_string(), key],
            |row| row.get::<_, i64>(0),
        )? as u64;
        let entry = SharedContextEntry {
            key: key.to_owned(),
            value: value.to_owned(),
            author_worker: author_worker.map(str::to_owned),
            version,
            updated_at: now,
        };
        let update = write_event(
            &transaction,
            run,
            ContextUpdateKind::Entry,
            Some(key),
            author_worker,
        )?;
        transaction.commit()?;
        Ok((entry, update))
    }

    pub fn entry(&self, run: OrchestrationRunId, key: &str) -> Result<Option<SharedContextEntry>> {
        validate_key(key)?;
        let mut statement = self.connection.prepare_cached(
            "SELECT key, value, author_worker, version, updated_at
             FROM context_entries WHERE run_id = ?1 AND key = ?2",
        )?;
        statement
            .query_row(params![run.to_string(), key], entry_row)
            .optional()
            .map_err(Into::into)
    }

    pub fn entries(&self, run: OrchestrationRunId) -> Result<Vec<SharedContextEntry>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT key, value, author_worker, version, updated_at
             FROM context_entries WHERE run_id = ?1 ORDER BY key",
        )?;
        let rows = statement.query_map(params![run.to_string()], entry_row)?;
        collect_rows(rows)
    }

    pub fn entry_summaries(
        &self,
        run: OrchestrationRunId,
    ) -> Result<Vec<SharedContextEntrySummary>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT key, value_preview, author_worker, version, updated_at
             FROM context_entries INDEXED BY context_entries_run_summary
             WHERE run_id = ?1 ORDER BY key",
        )?;
        let rows = statement.query_map(params![run.to_string()], |row| {
            let updated_at: String = row.get(4)?;
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, i64>(3)?,
                updated_at,
            ))
        })?;
        rows.map(|row| {
            let (key, value_preview, author_worker, version, updated_at) = row?;
            Ok(SharedContextEntrySummary {
                key,
                value_preview,
                author_worker,
                version: version as u64,
                updated_at: parse_time(&updated_at)?,
            })
        })
        .collect()
    }

    pub fn entry_summaries_with_prefix(
        &self,
        run: OrchestrationRunId,
        prefix: &str,
    ) -> Result<Vec<SharedContextEntrySummary>> {
        self.entry_summaries_page(run, Some(prefix), None, None)
    }

    pub fn entry_summaries_page(
        &self,
        run: OrchestrationRunId,
        prefix: Option<&str>,
        after: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Vec<SharedContextEntrySummary>> {
        let (bound, inclusive) = match (prefix, after) {
            (Some(prefix), Some(after)) if after >= prefix => (after, false),
            (Some(prefix), _) => (prefix, true),
            (None, Some(after)) => (after, false),
            (None, None) => ("", true),
        };
        let key_condition = if inclusive { "key >= ?2" } else { "key > ?2" };
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT key, value_preview, author_worker, version, updated_at
             FROM context_entries INDEXED BY context_entries_run_summary
             WHERE run_id = ?1 AND {key_condition}
             ORDER BY key
             LIMIT ?3"
        ))?;
        let sqlite_limit = limit
            .map(i64::try_from)
            .transpose()
            .map_err(|_| {
                ContextError::InvalidInput("context list limit exceeds SQLite range".into())
            })?
            .unwrap_or(-1);
        let mut rows = statement.query(params![run.to_string(), bound, sqlite_limit])?;
        let mut summaries = Vec::new();
        while let Some(row) = rows.next()? {
            let key: String = row.get(0)?;
            if let Some(prefix) = prefix
                && !key.starts_with(prefix)
            {
                break;
            }
            let updated_at: String = row.get(4)?;
            summaries.push(SharedContextEntrySummary {
                key,
                value_preview: row.get(1)?,
                author_worker: row.get(2)?,
                version: row.get::<_, i64>(3)? as u64,
                updated_at: parse_time(&updated_at)?,
            });
        }
        Ok(summaries)
    }

    pub fn record_handoff(
        &mut self,
        run: OrchestrationRunId,
        handoff: &HandoffRecord,
    ) -> Result<ContextUpdate> {
        validate_worker(&handoff.worker)?;
        self.ensure_run(run)?;
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO handoffs (
                run_id, worker, summary, summary_preview, changed_files, branch, verification_status,
                open_questions, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(run_id, worker) DO UPDATE SET
                summary = excluded.summary,
                summary_preview = excluded.summary_preview,
                changed_files = excluded.changed_files,
                branch = excluded.branch,
                verification_status = excluded.verification_status,
                open_questions = excluded.open_questions,
                updated_at = excluded.updated_at",
            params![
                run.to_string(),
                handoff.worker,
                handoff.summary,
                preview(&handoff.summary, 160),
                serde_json::to_string(&handoff.changed_files)?,
                handoff.branch,
                handoff.verification_status.to_string(),
                serde_json::to_string(&handoff.open_questions)?,
                handoff.updated_at.to_rfc3339(),
            ],
        )?;
        let update = write_event(
            &transaction,
            run,
            ContextUpdateKind::Handoff,
            Some(&handoff.worker),
            Some(&handoff.worker),
        )?;
        transaction.commit()?;
        Ok(update)
    }

    pub fn handoffs(&self, run: OrchestrationRunId) -> Result<Vec<HandoffRecord>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT worker, summary, changed_files, branch, verification_status, open_questions, updated_at
             FROM handoffs WHERE run_id = ?1 ORDER BY updated_at DESC, worker",
        )?;
        let rows = statement.query_map(params![run.to_string()], |row| {
            let changed_files: String = row.get(2)?;
            let status: String = row.get(4)?;
            let open_questions: String = row.get(5)?;
            let updated_at: String = row.get(6)?;
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                changed_files,
                row.get::<_, Option<String>>(3)?,
                status,
                open_questions,
                updated_at,
            ))
        })?;
        rows.map(|row| {
            let (worker, summary, changed_files, branch, status, open_questions, updated_at): (
                String,
                String,
                String,
                Option<String>,
                String,
                String,
                String,
            ) = row?;
            Ok(HandoffRecord {
                worker,
                summary,
                changed_files: serde_json::from_str(&changed_files)?,
                branch,
                verification_status: status.parse().map_err(|_| {
                    ContextError::InvalidInput(format!("invalid verification status {status}"))
                })?,
                open_questions: serde_json::from_str(&open_questions)?,
                updated_at: parse_time(&updated_at)?,
            })
        })
        .collect()
    }

    pub fn handoff(&self, run: OrchestrationRunId, worker: &str) -> Result<Option<HandoffRecord>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT worker, summary, changed_files, branch, verification_status, open_questions, updated_at
             FROM handoffs WHERE run_id = ?1 AND worker = ?2",
        )?;
        statement
            .query_row(params![run.to_string(), worker], |row| {
                let changed_files: String = row.get(2)?;
                let status: String = row.get(4)?;
                let open_questions: String = row.get(5)?;
                let updated_at: String = row.get(6)?;
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    changed_files,
                    row.get::<_, Option<String>>(3)?,
                    status,
                    open_questions,
                    updated_at,
                ))
            })
            .optional()?
            .map(
                |(worker, summary, changed_files, branch, status, open_questions, updated_at)| {
                    Ok(HandoffRecord {
                        worker,
                        summary,
                        changed_files: serde_json::from_str(&changed_files)?,
                        branch,
                        verification_status: status.parse().map_err(|_| {
                            ContextError::InvalidInput(format!(
                                "invalid verification status {status}"
                            ))
                        })?,
                        open_questions: serde_json::from_str(&open_questions)?,
                        updated_at: parse_time(&updated_at)?,
                    })
                },
            )
            .transpose()
    }

    pub fn update_ownership(
        &mut self,
        run: OrchestrationRunId,
        worker: &str,
        patch: &OwnershipPatch,
    ) -> Result<(OwnershipRecord, ContextUpdate)> {
        validate_worker(worker)?;
        self.ensure_run(run)?;
        let now = Utc::now();
        let inserted_globs = patch.globs.clone().unwrap_or_default();
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO ownership (run_id, worker, worktree_path, branch, globs, globs_preview, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(run_id, worker) DO UPDATE SET
                worktree_path = CASE WHEN ?8 THEN excluded.worktree_path ELSE ownership.worktree_path END,
                branch = CASE WHEN ?9 THEN excluded.branch ELSE ownership.branch END,
                globs = CASE WHEN ?10 THEN excluded.globs ELSE ownership.globs END,
                globs_preview = CASE WHEN ?10 THEN excluded.globs_preview ELSE ownership.globs_preview END,
                updated_at = excluded.updated_at",
            params![
                run.to_string(),
                worker,
                patch.worktree_path.clone().flatten(),
                patch.branch.clone().flatten(),
                serde_json::to_string(&inserted_globs)?,
                serde_json::to_string(&globs_preview(&inserted_globs))?,
                now.to_rfc3339(),
                patch.worktree_path.is_some(),
                patch.branch.is_some(),
                patch.globs.is_some(),
            ],
        )?;
        let update = write_event(
            &transaction,
            run,
            ContextUpdateKind::Ownership,
            Some(worker),
            Some(worker),
        )?;
        let ownership = read_ownership_for_worker(&transaction, run, worker)?
            .ok_or(ContextError::RunNotFound(run))?;
        transaction.commit()?;
        Ok((ownership, update))
    }

    pub fn set_ownership(
        &mut self,
        run: OrchestrationRunId,
        ownership: &OwnershipRecord,
    ) -> Result<ContextUpdate> {
        validate_worker(&ownership.worker)?;
        self.ensure_run(run)?;
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO ownership (run_id, worker, worktree_path, branch, globs, globs_preview, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(run_id, worker) DO UPDATE SET
                worktree_path = excluded.worktree_path,
                branch = excluded.branch,
                globs = excluded.globs,
                globs_preview = excluded.globs_preview,
                updated_at = excluded.updated_at",
            params![
                run.to_string(),
                ownership.worker,
                ownership.worktree_path,
                ownership.branch,
                serde_json::to_string(&ownership.globs)?,
                serde_json::to_string(&globs_preview(&ownership.globs))?,
                ownership.updated_at.to_rfc3339(),
            ],
        )?;
        let update = write_event(
            &transaction,
            run,
            ContextUpdateKind::Ownership,
            Some(&ownership.worker),
            Some(&ownership.worker),
        )?;
        transaction.commit()?;
        Ok(update)
    }

    pub fn ownership(&self, run: OrchestrationRunId) -> Result<Vec<OwnershipRecord>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT worker, worktree_path, branch, globs, updated_at
             FROM ownership WHERE run_id = ?1 ORDER BY worker",
        )?;
        let rows = statement.query_map(params![run.to_string()], |row| {
            let globs: String = row.get(3)?;
            let updated_at: String = row.get(4)?;
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                globs,
                updated_at,
            ))
        })?;
        rows.map(|row| {
            let (worker, worktree_path, branch, globs, updated_at): (
                String,
                Option<String>,
                Option<String>,
                String,
                String,
            ) = row?;
            Ok(OwnershipRecord {
                worker,
                worktree_path,
                branch,
                globs: serde_json::from_str(&globs)?,
                updated_at: parse_time(&updated_at)?,
            })
        })
        .collect()
    }

    fn run_preamble_brief(&self, run: OrchestrationRunId) -> Result<Option<PreambleBrief>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT name, goal_preview, constraints_preview, verification_preview
             FROM runs INDEXED BY runs_brief_preview WHERE run_id = ?1",
        )?;
        statement
            .query_row(params![run.to_string()], |row| {
                let verification_preview: String = row.get(3)?;
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    verification_preview,
                ))
            })
            .optional()?
            .map(|(name, goal, constraints, verification_preview)| {
                Ok(PreambleBrief {
                    name,
                    goal,
                    constraints,
                    verification_commands: serde_json::from_str(&verification_preview)?,
                })
            })
            .transpose()
    }

    fn ownership_preview_for_worker(
        &self,
        run: OrchestrationRunId,
        worker: &str,
    ) -> Result<Option<(Vec<String>, Option<String>)>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT globs_preview, branch
             FROM ownership INDEXED BY ownership_run_preview
             WHERE run_id = ?1 AND worker = ?2",
        )?;
        statement
            .query_row(params![run.to_string(), worker], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .optional()?
            .map(|(globs, branch)| {
                serde_json::from_str(&globs)
                    .map(|globs| (globs, branch))
                    .map_err(Into::into)
            })
            .transpose()
    }

    pub fn ownership_summaries(&self, run: OrchestrationRunId) -> Result<Vec<OwnershipSummary>> {
        self.ownership_summaries_page(run, None, None)
    }

    pub fn ownership_summaries_page(
        &self,
        run: OrchestrationRunId,
        after_worker: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Vec<OwnershipSummary>> {
        let key_condition = if after_worker.is_some() {
            "worker > ?2"
        } else {
            "worker >= ?2"
        };
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT worker, worktree_path, branch, globs_preview, updated_at
             FROM ownership INDEXED BY ownership_run_summary
             WHERE run_id = ?1 AND {key_condition}
             ORDER BY worker
             LIMIT ?3"
        ))?;
        let sqlite_limit = limit
            .map(i64::try_from)
            .transpose()
            .map_err(|_| {
                ContextError::InvalidInput("ownership list limit exceeds SQLite range".into())
            })?
            .unwrap_or(-1);
        let rows = statement.query_map(
            params![run.to_string(), after_worker.unwrap_or(""), sqlite_limit],
            |row| {
                let globs_preview: String = row.get(3)?;
                let updated_at: String = row.get(4)?;
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    globs_preview,
                    updated_at,
                ))
            },
        )?;
        rows.map(|row| {
            let (worker, worktree_path, branch, globs_preview, updated_at): (
                String,
                Option<String>,
                Option<String>,
                String,
                String,
            ) = row?;
            Ok(OwnershipSummary {
                worker,
                worktree_path,
                branch,
                globs_preview: serde_json::from_str(&globs_preview)?,
                updated_at: parse_time(&updated_at)?,
            })
        })
        .collect()
    }

    pub fn ownership_for_worker(
        &self,
        run: OrchestrationRunId,
        worker: &str,
    ) -> Result<Option<OwnershipRecord>> {
        read_ownership_for_worker(&self.connection, run, worker)
    }

    fn handoff_previews(
        &self,
        run: OrchestrationRunId,
        limit: usize,
    ) -> Result<Vec<(String, VerificationStatus, String)>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT worker, verification_status, summary_preview
             FROM handoffs
             WHERE run_id = ?1
             ORDER BY updated_at DESC, worker
             LIMIT ?2",
        )?;
        let rows = statement.query_map(params![run.to_string(), limit as i64], |row| {
            let status: String = row.get(1)?;
            Ok((row.get::<_, String>(0)?, status, row.get::<_, String>(2)?))
        })?;
        rows.map(|row| {
            let (worker, status, summary) = row?;
            let status = status.parse().map_err(|_| {
                ContextError::InvalidInput(format!("invalid verification status {status}"))
            })?;
            Ok((worker, status, summary))
        })
        .collect()
    }

    pub fn events_after(
        &self,
        run: OrchestrationRunId,
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT id, run_id, kind, subject, worker, created_at
             FROM context_events
             WHERE run_id = ?1 AND id > ?2
             ORDER BY id LIMIT ?3",
        )?;
        let rows = statement.query_map(
            params![run.to_string(), after_sequence as i64, limit as i64],
            event_row,
        )?;
        collect_rows(rows)
    }

    pub fn latest_sequence(&self, run: OrchestrationRunId) -> Result<u64> {
        let mut statement = self
            .connection
            .prepare_cached("SELECT COALESCE(MAX(id), 0) FROM context_events WHERE run_id = ?1")?;
        Ok(statement.query_row(params![run.to_string()], |row| row.get::<_, i64>(0))? as u64)
    }

    pub fn render_preamble(
        &self,
        run: OrchestrationRunId,
        worker: Option<&str>,
        max_bytes: usize,
    ) -> Result<String> {
        let info = self
            .run_preamble_brief(run)?
            .ok_or(ContextError::RunNotFound(run))?;
        let mut preamble = String::with_capacity(max_bytes.min(8192));
        preamble.push_str("# Shared orchestration context\n");
        preamble.push_str(&format!("Run: {run}"));
        if !info.name.is_empty() {
            preamble.push_str(&format!(" ({})", first_line(&info.name, 80)));
        }
        preamble.push('\n');
        if let Some(worker) = worker {
            preamble.push_str(&format!("Worker: {}\n", first_line(worker, 80)));
        }
        if !info.goal.is_empty() {
            preamble.push_str(&format!("Goal: {}\n", first_line(&info.goal, 240)));
        }
        if !info.constraints.is_empty() {
            preamble.push_str(&format!(
                "Constraints: {}\n",
                first_line(&info.constraints, 240)
            ));
        }
        if !info.verification_commands.is_empty() {
            preamble.push_str("Verification:\n");
            for command in info.verification_commands.iter().take(8) {
                preamble.push_str(&format!("- {}\n", first_line(command, 160)));
            }
        }

        if let Some(worker) = worker
            && let Some((globs, branch)) = self.ownership_preview_for_worker(run, worker)?
        {
            preamble.push_str("Owned paths:\n");
            for glob in &globs {
                preamble.push_str(&format!("- {}\n", first_line(glob, 120)));
            }
            if let Some(branch) = &branch {
                preamble.push_str(&format!("Branch: {}\n", first_line(branch, 120)));
            }
        }

        let mut statement = self.connection.prepare_cached(
            "SELECT key, value_preview, author_worker, version
             FROM context_entries
             WHERE run_id = ?1
             ORDER BY updated_at DESC, key
             LIMIT ?2",
        )?;
        let entries = statement.query_map(
            params![run.to_string(), PREAMBLE_ENTRY_LIMIT as i64],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            },
        )?;
        for (count, entry) in entries.enumerate() {
            let (key, preview, author, version): (String, String, Option<String>, i64) = entry?;
            if count == 0 {
                preamble.push_str(
                    "Context keys (use `hyperlattice context get <key>` for full values):\n",
                );
            }
            let author = author.as_deref().unwrap_or("unknown");
            preamble.push_str(&format!(
                "- {key} v{version} by {author}: {}\n",
                first_line(&preview, 120)
            ));
        }

        let handoffs = self.handoff_previews(run, PREAMBLE_HANDOFF_LIMIT)?;
        if !handoffs.is_empty() {
            preamble.push_str("Recent handoffs:\n");
            for (worker, status, summary) in handoffs {
                preamble.push_str(&format!(
                    "- {} [{}]: {}\n",
                    first_line(&worker, 80),
                    status,
                    first_line(&summary, 160)
                ));
            }
        }
        Ok(truncate_bytes(&preamble, max_bytes))
    }

    fn ensure_run(&self, run: OrchestrationRunId) -> Result<()> {
        let mut statement = self
            .connection
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM runs WHERE run_id = ?1)")?;
        let exists = statement.query_row(params![run.to_string()], |row| row.get::<_, bool>(0))?;
        if exists {
            Ok(())
        } else {
            Err(ContextError::RunNotFound(run))
        }
    }
}

#[cfg(unix)]
fn secure_database_file(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;

    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)?;
    rustix::fs::fchmod(&file, rustix::fs::Mode::from_raw_mode(0o600))
        .map_err(|error| std::io::Error::from_raw_os_error(error.raw_os_error()))
}

#[cfg(not(unix))]
fn secure_database_file(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

fn migrate_column(
    connection: &Connection,
    table: &str,
    column: &str,
    alter: &str,
    backfill: &str,
) -> rusqlite::Result<bool> {
    let mut statement = connection.prepare(&format!("PRAGMA table_info({table})"))?;
    let exists = statement
        .query_map([], |row| row.get::<_, String>(1))?
        .any(|name| name.is_ok_and(|name| name == column));
    if !exists {
        let migration = if backfill.is_empty() {
            format!("{alter};")
        } else {
            format!("{alter};{backfill};")
        };
        connection.execute_batch(&migration)?;
    }
    Ok(!exists)
}

fn column_exists(connection: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    let mut statement = connection.prepare(&format!("PRAGMA table_info({table})"))?;
    Ok(statement
        .query_map([], |row| row.get::<_, String>(1))?
        .any(|name| name.is_ok_and(|name| name == column)))
}

fn ensure_brief_preview_migration(connection: &mut Connection) -> Result<()> {
    const MIGRATION: &str = "run_brief_previews_v1";
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let done = transaction
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM context_migrations WHERE name = ?1)",
            params![MIGRATION],
            |row| row.get::<_, i64>(0),
        )
        .map(|exists| exists != 0)?;
    if !done {
        for (column, alter) in [
            (
                "goal_preview",
                "ALTER TABLE runs ADD COLUMN goal_preview TEXT NOT NULL DEFAULT ''",
            ),
            (
                "constraints_preview",
                "ALTER TABLE runs ADD COLUMN constraints_preview TEXT NOT NULL DEFAULT ''",
            ),
            (
                "verification_preview",
                "ALTER TABLE runs ADD COLUMN verification_preview TEXT NOT NULL DEFAULT '[]'",
            ),
        ] {
            if !column_exists(&transaction, "runs", column)? {
                transaction.execute_batch(alter)?;
            }
        }
        let updates = {
            let mut select = transaction
                .prepare("SELECT run_id, goal, constraints, verification_commands FROM runs")?;
            let mut rows = select.query([])?;
            let mut updates = Vec::new();
            while let Some(row) = rows.next()? {
                let run: String = row.get(0)?;
                let goal: String = row.get(1)?;
                let constraints: String = row.get(2)?;
                let verification: String = row.get(3)?;
                let verification: Vec<String> = serde_json::from_str(&verification)?;
                updates.push((
                    run,
                    first_line(&goal, 240),
                    first_line(&constraints, 240),
                    serde_json::to_string(&commands_preview(&verification))?,
                ));
            }
            updates
        };
        let mut update = transaction.prepare(
            "UPDATE runs SET goal_preview = ?2, constraints_preview = ?3, verification_preview = ?4
             WHERE run_id = ?1",
        )?;
        for (run, goal, constraints, verification) in updates {
            update.execute(params![run, goal, constraints, verification])?;
        }
        drop(update);
        transaction.execute(
            "INSERT INTO context_migrations (name, completed_at) VALUES (?1, ?2)",
            params![MIGRATION, Utc::now().to_rfc3339()],
        )?;
    }
    transaction.commit()?;
    Ok(())
}

fn ensure_ownership_preview_migration(connection: &mut Connection) -> Result<()> {
    const MIGRATION: &str = "ownership_globs_preview_v1";
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let done = transaction
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM context_migrations WHERE name = ?1)",
            params![MIGRATION],
            |row| row.get::<_, i64>(0),
        )
        .map(|exists| exists != 0)?;
    if !done {
        if !column_exists(&transaction, "ownership", "globs_preview")? {
            transaction.execute_batch(
                "ALTER TABLE ownership ADD COLUMN globs_preview TEXT NOT NULL DEFAULT '[]'",
            )?;
        }
        backfill_ownership_previews(&transaction)?;
        transaction.execute(
            "INSERT INTO context_migrations (name, completed_at) VALUES (?1, ?2)",
            params![MIGRATION, Utc::now().to_rfc3339()],
        )?;
    }
    transaction.commit()?;
    Ok(())
}

fn read_ownership_for_worker(
    connection: &Connection,
    run: OrchestrationRunId,
    worker: &str,
) -> Result<Option<OwnershipRecord>> {
    let mut statement = connection.prepare_cached(
        "SELECT worker, worktree_path, branch, globs, updated_at
         FROM ownership WHERE run_id = ?1 AND worker = ?2",
    )?;
    statement
        .query_row(params![run.to_string(), worker], |row| {
            let globs: String = row.get(3)?;
            let updated_at: String = row.get(4)?;
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                globs,
                updated_at,
            ))
        })
        .optional()?
        .map(|(worker, worktree_path, branch, globs, updated_at)| {
            Ok(OwnershipRecord {
                worker,
                worktree_path,
                branch,
                globs: serde_json::from_str(&globs)?,
                updated_at: parse_time(&updated_at)?,
            })
        })
        .transpose()
}

fn backfill_ownership_previews(connection: &Connection) -> Result<()> {
    let mut select = connection.prepare("SELECT run_id, worker, globs FROM ownership")?;
    let updates = {
        let rows = select.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let mut updates = Vec::new();
        for row in rows {
            let (run, worker, globs) = row?;
            let globs: Vec<String> = serde_json::from_str(&globs)?;
            updates.push((run, worker, serde_json::to_string(&globs_preview(&globs))?));
        }
        updates
    };
    let mut update = connection
        .prepare("UPDATE ownership SET globs_preview = ?3 WHERE run_id = ?1 AND worker = ?2")?;
    for (run, worker, preview) in updates {
        update.execute(params![run, worker, preview])?;
    }
    Ok(())
}

fn commands_preview(commands: &[String]) -> Vec<String> {
    commands
        .iter()
        .take(8)
        .map(|command| first_line(command, 160))
        .collect()
}

fn globs_preview(globs: &[String]) -> Vec<String> {
    globs
        .iter()
        .take(16)
        .map(|glob| first_line(glob, 120))
        .collect()
}

fn preview(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn collect_rows<T>(
    rows: rusqlite::MappedRows<'_, impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>>,
) -> Result<Vec<T>> {
    rows.collect::<std::result::Result<Vec<_>, _>>()
        .map_err(Into::into)
}

fn entry_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SharedContextEntry> {
    let updated_at: String = row.get(4)?;
    Ok(SharedContextEntry {
        key: row.get(0)?,
        value: row.get(1)?,
        author_worker: row.get(2)?,
        version: row.get::<_, i64>(3)? as u64,
        updated_at: parse_time_sql(&updated_at)?,
    })
}

fn event_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ContextUpdate> {
    let kind: String = row.get(2)?;
    let updated_at: String = row.get(5)?;
    Ok(ContextUpdate {
        sequence: row.get::<_, i64>(0)? as u64,
        run: row
            .get::<_, String>(1)?
            .parse()
            .map_err(|error| sql_invalid(format!("invalid run id: {error}")))?,
        kind: kind
            .parse()
            .map_err(|_| sql_invalid(format!("invalid context event kind {kind}")))?,
        subject: row.get(3)?,
        worker: row.get(4)?,
        updated_at: parse_time_sql(&updated_at)?,
    })
}

fn write_event(
    transaction: &Transaction<'_>,
    run: OrchestrationRunId,
    kind: ContextUpdateKind,
    subject: Option<&str>,
    worker: Option<&str>,
) -> Result<ContextUpdate> {
    let now = Utc::now();
    let mut statement = transaction.prepare_cached(
        "INSERT INTO context_events (run_id, kind, subject, worker, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    statement.execute(params![
        run.to_string(),
        kind.to_string(),
        subject,
        worker,
        now.to_rfc3339(),
    ])?;
    drop(statement);
    Ok(ContextUpdate {
        sequence: transaction.last_insert_rowid() as u64,
        run,
        kind,
        subject: subject.map(str::to_owned),
        worker: worker.map(str::to_owned),
        updated_at: now,
    })
}

fn validate_key(key: &str) -> Result<()> {
    if key.trim().is_empty() {
        return Err(ContextError::InvalidInput(
            "context keys cannot be empty".into(),
        ));
    }
    if key.len() > 256 {
        return Err(ContextError::InvalidInput(
            "context keys cannot exceed 256 bytes".into(),
        ));
    }
    Ok(())
}

fn validate_worker(worker: &str) -> Result<()> {
    if worker.trim().is_empty() {
        return Err(ContextError::InvalidInput(
            "worker labels cannot be empty".into(),
        ));
    }
    Ok(())
}

fn parse_time(text: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .map(|time| time.with_timezone(&Utc))
        .map_err(|error| ContextError::InvalidInput(format!("invalid context timestamp: {error}")))
}

fn parse_time_sql(text: &str) -> rusqlite::Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .map(|time| time.with_timezone(&Utc))
        .map_err(|error| sql_invalid(format!("invalid context timestamp: {error}")))
}

fn sql_invalid(message: String) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        0,
        rusqlite::types::Type::Text,
        Box::new(ContextError::InvalidInput(message)),
    )
}

fn first_line(text: &str, max_chars: usize) -> String {
    let line = text.lines().next().unwrap_or_default();
    let mut output = String::new();
    let mut chars = line.chars();
    for _ in 0..max_chars {
        let Some(character) = chars.next() else {
            return output;
        };
        output.push(character);
    }
    if chars.next().is_some() {
        output.push('…');
    }
    output
}

fn truncate_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    if max_bytes <= 3 {
        let end = floor_char_boundary(text, max_bytes);
        return text[..end].to_owned();
    }
    let end = floor_char_boundary(text, max_bytes - 3);
    format!("{}...", &text[..end])
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_core::VerificationStatus;

    #[cfg(unix)]
    #[test]
    fn database_files_are_owner_private() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("context.db");
        let _store = ContextStore::open(&path).unwrap();
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);

        let target = dir.path().join("target");
        std::fs::write(&target, "unrelated").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        let link = dir.path().join("linked.db");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(ContextStore::open(&link).is_err());
        assert_eq!(
            target.metadata().unwrap().permissions().mode() & 0o777,
            0o644
        );
    }

    #[test]
    fn entries_are_versioned_and_events_are_ordered() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ContextStore::open(dir.path().join("context.db")).unwrap();
        let run = store.create_run(Some("test"), Some("goal"), None).unwrap();
        let (first, first_event) = store
            .set_entry(run, "contract", "one", Some("worker-a"))
            .unwrap();
        let (second, second_event) = store
            .set_entry(run, "contract", "two", Some("worker-b"))
            .unwrap();
        assert_eq!(first.version, 1);
        assert_eq!(second.version, 2);
        assert!(first_event.sequence < second_event.sequence);
        assert_eq!(store.entry(run, "contract").unwrap().unwrap().value, "two");
        let events = store.events_after(run, 0, 10).unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(events[1].kind, ContextUpdateKind::Entry);
        assert_eq!(events[1].subject.as_deref(), Some("contract"));
    }

    #[test]
    fn handoffs_and_ownership_survive_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("context.db");
        let run;
        {
            let mut store = ContextStore::open(&path).unwrap();
            run = store.create_run(None, None, None).unwrap();
            store
                .record_handoff(
                    run,
                    &HandoffRecord {
                        worker: "worker-a".into(),
                        summary: "implemented store".into(),
                        changed_files: vec!["crates/engine/src/context.rs".into()],
                        branch: Some("branch".into()),
                        verification_status: VerificationStatus::Ok,
                        open_questions: vec!["none".into()],
                        updated_at: Utc::now(),
                    },
                )
                .unwrap();
            store
                .set_ownership(
                    run,
                    &OwnershipRecord {
                        worker: "worker-a".into(),
                        worktree_path: Some("/tmp/worktree".into()),
                        branch: Some("branch".into()),
                        globs: vec!["crates/engine/**".into()],
                        updated_at: Utc::now(),
                    },
                )
                .unwrap();
        }
        let store = ContextStore::open(&path).unwrap();
        assert_eq!(store.handoffs(run).unwrap()[0].summary, "implemented store");
        assert_eq!(
            store.ownership(run).unwrap()[0].globs[0],
            "crates/engine/**"
        );
    }

    #[test]
    fn preambles_are_bounded_and_include_key_previews() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ContextStore::open(dir.path().join("context.db")).unwrap();
        let run = store
            .create_run(Some("test"), Some("finish the blackboard"), None)
            .unwrap();
        store
            .set_entry(run, "contract", &"x".repeat(4096), Some("worker-a"))
            .unwrap();
        store
            .set_ownership(
                run,
                &OwnershipRecord {
                    worker: "worker-a".into(),
                    worktree_path: None,
                    branch: None,
                    globs: vec!["crates/engine/**".into()],
                    updated_at: Utc::now(),
                },
            )
            .unwrap();
        let preamble = store.render_preamble(run, Some("worker-a"), 1024).unwrap();
        assert!(preamble.len() <= 1024, "{}", preamble.len());
        assert!(preamble.contains("finish the blackboard"));
        assert!(preamble.contains("contract v1"));
        assert!(preamble.contains("crates/engine/**"));
    }

    #[test]
    fn brief_field_updates_merge_instead_of_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ContextStore::open(dir.path().join("context.db")).unwrap();
        let run = store.create_run(Some("test"), None, None).unwrap();
        store.update_brief(run, Some("goal"), None, None).unwrap();
        store
            .update_brief(run, None, Some("constraints"), None)
            .unwrap();
        let commands = vec!["cargo test".to_owned()];
        store
            .update_brief(run, None, None, Some(&commands))
            .unwrap();
        let brief = store.brief(run).unwrap().unwrap();
        assert_eq!(brief.goal, "goal");
        assert_eq!(brief.constraints, "constraints");
        assert_eq!(brief.verification_commands, commands);
    }

    #[test]
    fn legacy_ownership_databases_gain_bounded_previews() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("context.db");
        let run = OrchestrationRunId::random();
        let long_glob = format!("crates/{}**", "x".repeat(200));
        let long_goal = format!("goal-{}", "g".repeat(500));
        let commands: Vec<String> = (0..12)
            .map(|index| format!("command-{index}-{}", "c".repeat(220)))
            .collect();
        {
            let connection = Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE runs (
                        run_id TEXT PRIMARY KEY,
                        project_id TEXT,
                        name TEXT NOT NULL DEFAULT '',
                        goal TEXT NOT NULL DEFAULT '',
                        constraints TEXT NOT NULL DEFAULT '',
                        verification_commands TEXT NOT NULL DEFAULT '[]',
                        created_at TEXT NOT NULL,
                        updated_at TEXT NOT NULL
                    );
                    CREATE TABLE ownership (
                        run_id TEXT NOT NULL,
                        worker TEXT NOT NULL,
                        worktree_path TEXT,
                        branch TEXT,
                        globs TEXT NOT NULL,
                        updated_at TEXT NOT NULL,
                        PRIMARY KEY (run_id, worker)
                    );",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO runs (run_id, goal, verification_commands, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?4)",
                    params![
                        run.to_string(),
                        long_goal,
                        serde_json::to_string(&commands).unwrap(),
                        Utc::now().to_rfc3339()
                    ],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO ownership (run_id, worker, branch, globs, updated_at)
                     VALUES (?1, 'worker-a', 'main', ?2, ?3)",
                    params![
                        run.to_string(),
                        serde_json::to_string(&vec![long_glob.clone()]).unwrap(),
                        Utc::now().to_rfc3339()
                    ],
                )
                .unwrap();
        }

        let store = ContextStore::open(&path).unwrap();
        let preamble = store.render_preamble(run, Some("worker-a"), 4096).unwrap();
        assert!(preamble.contains(&"x".repeat(100)));
        assert!(preamble.contains('…'));
        assert!(!preamble.contains(&long_glob));
        assert!(!preamble.contains(&long_goal));
        assert!(preamble.matches("Verification:\n").count() <= 1);
        assert_eq!(preamble.matches("command-").count(), 8);
        let ownership = store
            .ownership_for_worker(run, "worker-a")
            .unwrap()
            .unwrap();
        assert_eq!(ownership.globs, vec![long_glob]);
    }

    #[test]
    fn ownership_summaries_page_by_worker_keyset() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ContextStore::open(dir.path().join("context.db")).unwrap();
        let run = store.create_run(Some("test"), None, None).unwrap();
        for worker in ["worker-a", "worker-b", "worker-c"] {
            store
                .update_ownership(
                    run,
                    worker,
                    &OwnershipPatch {
                        globs: Some(vec!["crates/**".into()]),
                        ..OwnershipPatch::default()
                    },
                )
                .unwrap();
        }
        let page = store.ownership_summaries_page(run, None, Some(2)).unwrap();
        let workers: Vec<_> = page.iter().map(|record| record.worker.as_str()).collect();
        assert_eq!(workers, ["worker-a", "worker-b"]);
        let next = store
            .ownership_summaries_page(run, Some("worker-b"), Some(2))
            .unwrap();
        let workers: Vec<_> = next.iter().map(|record| record.worker.as_str()).collect();
        assert_eq!(workers, ["worker-c"]);
        assert!(
            store
                .ownership_summaries_page(run, None, Some(usize::MAX))
                .is_err()
        );
    }

    #[test]
    fn ownership_patches_merge_instead_of_replacing_unspecified_fields() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ContextStore::open(dir.path().join("context.db")).unwrap();
        let run = store.create_run(Some("test"), None, None).unwrap();
        store
            .update_ownership(
                run,
                "worker-a",
                &OwnershipPatch {
                    worktree_path: Some(Some("/tmp/worker".into())),
                    branch: Some(Some("old".into())),
                    globs: Some(vec!["crates/**".into()]),
                },
            )
            .unwrap();
        let (ownership, _) = store
            .update_ownership(
                run,
                "worker-a",
                &OwnershipPatch {
                    branch: Some(Some("new".into())),
                    ..OwnershipPatch::default()
                },
            )
            .unwrap();
        assert_eq!(ownership.worktree_path.as_deref(), Some("/tmp/worker"));
        assert_eq!(ownership.branch.as_deref(), Some("new"));
        assert_eq!(ownership.globs, vec!["crates/**"]);
    }

    #[test]
    fn ownership_summaries_use_bounded_previews() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ContextStore::open(dir.path().join("context.db")).unwrap();
        let run = store.create_run(Some("test"), None, None).unwrap();
        let long_glob = format!("crates/{}", "x".repeat(300));
        store
            .set_ownership(
                run,
                &OwnershipRecord {
                    worker: "worker-a".into(),
                    worktree_path: Some("/tmp/worker".into()),
                    branch: Some("branch".into()),
                    globs: vec![long_glob.clone(), "crates/engine/**".into()],
                    updated_at: Utc::now(),
                },
            )
            .unwrap();
        let summaries = store.ownership_summaries(run).unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].worker, "worker-a");
        assert_eq!(summaries[0].globs_preview.len(), 2);
        assert!(summaries[0].globs_preview[0].ends_with('…'));
        assert!(!summaries[0].globs_preview.contains(&long_glob));
    }

    #[test]
    fn entry_prefixes_use_ordered_index_ranges() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ContextStore::open(dir.path().join("context.db")).unwrap();
        let run = store.create_run(Some("test"), None, None).unwrap();
        for key in ["alpha", "alphabet", "beta", "alps"] {
            store.set_entry(run, key, "value", None).unwrap();
        }
        let summaries = store.entry_summaries_with_prefix(run, "alph").unwrap();
        let keys: Vec<_> = summaries.iter().map(|entry| entry.key.as_str()).collect();
        assert_eq!(keys, ["alpha", "alphabet"]);
    }

    #[test]
    fn entry_pages_use_keyset_cursors_and_prefixes() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ContextStore::open(dir.path().join("context.db")).unwrap();
        let run = store.create_run(Some("test"), None, None).unwrap();
        for key in ["alpha", "alphabet", "alps", "beta"] {
            store.set_entry(run, key, "value", None).unwrap();
        }
        let page = store
            .entry_summaries_page(run, Some("alp"), None, Some(2))
            .unwrap();
        let keys: Vec<_> = page.iter().map(|entry| entry.key.as_str()).collect();
        assert_eq!(keys, ["alpha", "alphabet"]);
        let next = store
            .entry_summaries_page(run, Some("alp"), Some("alphabet"), Some(2))
            .unwrap();
        let keys: Vec<_> = next.iter().map(|entry| entry.key.as_str()).collect();
        assert_eq!(keys, ["alps"]);
        assert!(
            store
                .entry_summaries_page(run, None, None, Some(usize::MAX))
                .is_err()
        );
    }

    #[test]
    fn unicode_preambles_truncate_on_char_boundaries() {
        assert_eq!(truncate_bytes("abc", 2), "ab");
        assert_eq!(truncate_bytes("ééé", 3), "é");
        assert_eq!(truncate_bytes("abcdef", 5), "ab...");
    }
}

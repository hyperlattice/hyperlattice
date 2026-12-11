#![allow(unused_imports)]
use super::migrate::migrate_context_schema;
use super::*;
use hl_core::{
    ContextEntry, ContextScope, ContextUpdate, ContextUpdateKind, HandoffRecord, OwnershipRecord,
    RunBrief, SharedContext, SharedText, VerificationStatus, WorkerId, WorkerLabel,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

    pub(super) fn initialize(path: &Path) -> Result<Self> {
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
            CREATE TABLE IF NOT EXISTS context_migrations (
                name TEXT PRIMARY KEY,
                applied_at INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE IF NOT EXISTS context_latest_events (
                scope TEXT NOT NULL,
                kind TEXT NOT NULL,
                subject_key TEXT NOT NULL,
                subject_worker TEXT NOT NULL,
                id INTEGER NOT NULL,
                PRIMARY KEY(scope, kind, subject_key, subject_worker)
            ) STRICT, WITHOUT ROWID;
            CREATE INDEX IF NOT EXISTS entries_key_versions
                ON entries(scope, key, version);
            CREATE INDEX IF NOT EXISTS entries_scope_summary
                ON entries(scope, key, author_worker, version, updated_at);
            CREATE INDEX IF NOT EXISTS context_events_scope_id
                ON context_events(scope, id);
            CREATE INDEX IF NOT EXISTS handoffs_scope_count
                ON handoffs(scope);
            CREATE INDEX IF NOT EXISTS ownership_scope_count
                ON ownership(scope);
            CREATE INDEX IF NOT EXISTS context_events_scope_kind_id
                ON context_events(scope, kind, id);
            CREATE INDEX IF NOT EXISTS context_events_scope_key_id
                ON context_events(scope, key, id);
            CREATE INDEX IF NOT EXISTS context_events_scope_worker_id
                ON context_events(scope, worker, kind, id);
            CREATE INDEX IF NOT EXISTS context_latest_events_scope_id
                ON context_latest_events(scope, id);
            CREATE INDEX IF NOT EXISTS context_latest_events_scope_kind_id
                ON context_latest_events(scope, kind, id);",
        )?;
        migrate_context_schema(&mut connection)?;
        ensure_canonical_event_workers(&mut connection)?;
        ensure_latest_event_projection(&mut connection)?;
        ensure_projection_previews(&mut connection)?;
        connection.execute_batch(
            "CREATE INDEX IF NOT EXISTS handoffs_scope_preamble
                ON handoffs(scope, updated_at DESC, worker, worker_label, verification_status, summary_preview);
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
        let goal_preview = byte_preview(
            &sanitize_preamble_text(goal),
            PREAMBLE_PROJECTION_PREVIEW_BYTES,
        );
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
        let goal_preview = byte_preview(
            &sanitize_preamble_text(goal),
            PREAMBLE_PROJECTION_PREVIEW_BYTES,
        );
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

    pub fn set_entry(
        &mut self,
        scope: ContextScope,
        key: &str,
        value: &str,
        author_worker: Option<&WorkerId>,
    ) -> Result<ContextEntry> {
        validate_key(key)?;
        if author_worker.is_some_and(|worker| worker.0.is_nil()) {
            return Err(invalid("entry author worker cannot be the nil UUID"));
        }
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
        self.try_set_entries(
            scope,
            entries
                .into_iter()
                .map(Ok::<(String, String), ContextError>),
            author_worker,
        )
    }

    pub fn try_set_entries(
        &mut self,
        scope: ContextScope,
        entries: impl IntoIterator<Item = Result<(String, String)>>,
        author_worker: Option<&WorkerId>,
    ) -> Result<usize> {
        if author_worker.is_some_and(|worker| worker.0.is_nil()) {
            return Err(invalid("entry author worker cannot be the nil UUID"));
        }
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
            let (mut insert, mut latest) = prepare_event_inserter(&transaction)?;
            for entry in entries {
                let (key, value) = entry?;
                validate_key(&key)?;
                upsert.execute(params![scope_key, key, value, author.as_deref(), now])?;
                insert_prepared_event(
                    &mut insert,
                    &mut latest,
                    &scope_key,
                    ContextUpdateKind::Entry,
                    Some(&key),
                    author.as_deref(),
                    now,
                )?;
                count += 1;
            }
        }
        transaction.commit()?;
        Ok(count)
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
        let worktree_path = ownership
            .worktree
            .to_str()
            .ok_or_else(|| invalid("ownership worktree path must be valid UTF-8"))?;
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
                worktree_path,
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
}

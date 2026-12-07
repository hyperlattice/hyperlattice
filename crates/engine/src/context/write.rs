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

}

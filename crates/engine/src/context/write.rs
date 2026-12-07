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
            CREATE TABLE IF NOT EXISTS brief_goal_chunks (
                scope TEXT NOT NULL,
                chunk_index INTEGER NOT NULL,
                value_chunk TEXT NOT NULL,
                PRIMARY KEY (scope, chunk_index)
            ) STRICT, WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS brief_item_chunks (
                scope TEXT NOT NULL,
                kind TEXT NOT NULL,
                item_index INTEGER NOT NULL,
                chunk_index INTEGER NOT NULL,
                value_chunk TEXT NOT NULL,
                PRIMARY KEY (scope, kind, item_index, chunk_index)
            ) STRICT, WITHOUT ROWID;
            CREATE TRIGGER IF NOT EXISTS briefs_goal_chunks_update
            AFTER UPDATE OF goal ON briefs
            BEGIN
                DELETE FROM brief_goal_chunks WHERE scope = OLD.scope;
            END;
            CREATE TRIGGER IF NOT EXISTS briefs_goal_chunks_delete
            AFTER DELETE ON briefs
            BEGIN
                DELETE FROM brief_goal_chunks WHERE scope = OLD.scope;
            END;
            CREATE TRIGGER IF NOT EXISTS brief_item_chunks_update
            AFTER UPDATE OF value ON brief_items
            BEGIN
                DELETE FROM brief_item_chunks
                WHERE scope = OLD.scope AND kind = OLD.kind AND item_index = OLD.item_index;
            END;
            CREATE TRIGGER IF NOT EXISTS brief_item_chunks_delete
            AFTER DELETE ON brief_items
            BEGIN
                DELETE FROM brief_item_chunks
                WHERE scope = OLD.scope AND kind = OLD.kind AND item_index = OLD.item_index;
            END;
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
            CREATE TABLE IF NOT EXISTS entry_value_chunks (
                scope TEXT NOT NULL,
                key TEXT NOT NULL,
                chunk_index INTEGER NOT NULL,
                entry_version INTEGER NOT NULL,
                value_chunk TEXT NOT NULL,
                PRIMARY KEY (scope, key, chunk_index)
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
                summary_revision INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (scope, worker)
            ) STRICT, WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS handoff_summary_chunks (
                scope TEXT NOT NULL,
                worker TEXT NOT NULL,
                chunk_index INTEGER NOT NULL,
                summary_revision INTEGER NOT NULL,
                value_chunk TEXT NOT NULL,
                PRIMARY KEY (scope, worker, chunk_index)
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
            CREATE INDEX IF NOT EXISTS briefs_scope_stream
                ON briefs(scope, updated_at);
            CREATE INDEX IF NOT EXISTS brief_items_scope_stream
                ON brief_items(scope, kind, item_index);
            CREATE INDEX IF NOT EXISTS entries_scope_preview
                ON entries(scope, key, value_preview, author_worker, version, updated_at);
            CREATE INDEX IF NOT EXISTS handoffs_scope_preamble
                ON handoffs(scope, updated_at DESC, worker, worker_label, verification_status, summary_preview);
            CREATE INDEX IF NOT EXISTS handoffs_scope_stream
                ON handoffs(scope, updated_at DESC, worker, changed_files_json, branch, verification_status, open_questions_json, summary_revision);
            CREATE INDEX IF NOT EXISTS ownership_scope_preamble
                ON ownership(scope, worker, worker_label, owned_globs_preview);
            CREATE INDEX IF NOT EXISTS ownership_scope_record
                ON ownership(scope, worker, worker_label, worktree_path, branch);",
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
        insert_brief_goal_chunks(&transaction, &scope_key, goal)?;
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
        replace_entry_value_chunks(&transaction, &scope_key, key, version, value)?;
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
                    updated_at = excluded.updated_at
                 RETURNING version",
            )?;
            let mut event = transaction.prepare(
                "INSERT INTO context_events(scope, kind, key, worker, updated_at)
                 VALUES (?1, 'entry', ?2, ?3, ?4)",
            )?;
            for (key, value) in entries {
                validate_key(&key)?;
                let version = upsert.query_row(
                    params![scope_key, key, value, author, now, inline_preview(&value)],
                    |row| row.get::<_, i64>(0),
                )? as u64;
                replace_entry_value_chunks(&transaction, &scope_key, &key, version, &value)?;
                event.execute(params![scope_key, key, author, now])?;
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
        let summary_revision = transaction.query_row(
            "SELECT summary_revision FROM handoffs WHERE scope = ?1 AND worker = ?2",
            params![scope_key, worker],
            |row| row.get::<_, i64>(0),
        )? as u64;
        replace_handoff_summary_chunks(
            &transaction,
            &scope_key,
            &worker,
            summary_revision,
            handoff.summary.as_ref(),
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

}

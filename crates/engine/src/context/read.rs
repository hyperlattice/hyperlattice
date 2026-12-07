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


    pub fn fold_brief_chunk_streams<T>(
        &self,
        scope: ContextScope,
        init: T,
        mut fold_metadata: impl FnMut(T, chrono::DateTime<chrono::Utc>) -> T,
        mut fold_item: impl FnMut(T, &str, u64) -> T,
        mut fold_chunk: impl FnMut(T, &str) -> T,
    ) -> Result<Option<T>> {
        let scope_key = scope.storage_key();
        let _read_snapshot = ReadSnapshot::begin(&self.connection)?;
        let Some(updated_at) = self
            .connection
            .prepare_cached(
                "SELECT updated_at FROM briefs INDEXED BY briefs_scope_stream WHERE scope = ?1",
            )?
            .query_row(params![scope_key], |row| row.get::<_, i64>(0))
            .optional()?
        else {
            return Ok(None);
        };
        let mut acc = fold_metadata(init, time(updated_at));
        let mut saw_chunk = false;
        {
            let mut statement = self.connection.prepare_cached(
                "SELECT value_chunk FROM brief_goal_chunks
                 WHERE scope = ?1 ORDER BY chunk_index",
            )?;
            let mut rows = statement.query(params![scope_key])?;
            while let Some(row) = rows.next()? {
                saw_chunk = true;
                let chunk = row.get_ref(0)?.as_str()?;
                acc = fold_chunk(acc, chunk);
            }
        }
        if !saw_chunk {
            let goal = self
                .connection
                .prepare_cached("SELECT goal FROM briefs WHERE scope = ?1")?
                .query_row(params![scope_key], |row| row.get::<_, String>(0))
                .optional()?;
            if let Some(goal) = goal.filter(|goal| !goal.is_empty()) {
                acc = fold_chunk(acc, &goal);
            }
        }

        let items = {
            let mut statement = self.connection.prepare_cached(
                "SELECT kind, item_index
                 FROM brief_items INDEXED BY brief_items_scope_stream
                 WHERE scope = ?1 ORDER BY kind, item_index",
            )?;
            statement
                .query_map(params![scope_key], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?
        };
        let mut chunks = self.connection.prepare_cached(
            "SELECT value_chunk FROM brief_item_chunks
             WHERE scope = ?1 AND kind = ?2 AND item_index = ?3
             ORDER BY chunk_index",
        )?;
        let mut fallback = self.connection.prepare_cached(
            "SELECT value FROM brief_items
             WHERE scope = ?1 AND kind = ?2 AND item_index = ?3",
        )?;
        for (kind, item_index) in items {
            acc = fold_item(acc, &kind, item_index as u64);
            let mut saw_chunk = false;
            {
                let mut rows = chunks.query(params![scope_key, kind, item_index])?;
                while let Some(row) = rows.next()? {
                    saw_chunk = true;
                    let chunk = row.get_ref(0)?.as_str()?;
                    acc = fold_chunk(acc, chunk);
                }
            }
            if !saw_chunk {
                let value = fallback
                    .query_row(params![scope_key, kind, item_index], |row| {
                        row.get::<_, String>(0)
                    })
                    .optional()?;
                if let Some(value) = value.filter(|value| !value.is_empty()) {
                    acc = fold_chunk(acc, &value);
                }
            }
        }
        Ok(Some(acc))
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


    pub fn with_entry<T>(
        &self,
        scope: ContextScope,
        key: &str,
        fold: impl FnOnce(&ContextEntryMetadata, &str) -> T,
    ) -> Result<Option<T>> {
        validate_key(key)?;
        self.connection
            .prepare_cached(
                "SELECT value, author_worker, version, updated_at
                 FROM entries WHERE scope = ?1 AND key = ?2",
            )?
            .query_row(params![scope.storage_key(), key], |row| {
                let author_worker = row
                    .get::<_, Option<String>>(1)?
                    .map(|worker| {
                        worker.parse().map_err(|error: uuid::Error| {
                            rusqlite::types::FromSqlError::Other(error.into())
                        })
                    })
                    .transpose()?;
                let metadata = ContextEntryMetadata {
                    author_worker,
                    version: row.get::<_, i64>(2)? as u64,
                    updated_at: time(row.get::<_, i64>(3)?),
                };
                let value = row.get_ref(0)?.as_str()?;
                Ok(fold(&metadata, value))
            })
            .optional()
            .map_err(Into::into)
    }


    pub fn stream_entry_chunks<T>(
        &self,
        scope: ContextScope,
        key: &str,
        init: T,
        mut fold_metadata: impl FnMut(T, &ContextEntryMetadata) -> T,
        mut fold_chunk: impl FnMut(T, &str) -> T,
    ) -> Result<Option<T>> {
        validate_key(key)?;
        let scope_key = scope.storage_key();
        let _read_snapshot = ReadSnapshot::begin(&self.connection)?;
        let metadata = self
            .connection
            .prepare_cached(
                "SELECT author_worker, version, updated_at
                 FROM entries INDEXED BY entries_scope_preview
                 WHERE scope = ?1 AND key = ?2",
            )?
            .query_row(params![scope_key, key], |row| {
                let author_worker = row
                    .get::<_, Option<String>>(0)?
                    .map(|worker| {
                        worker.parse().map_err(|error: uuid::Error| {
                            rusqlite::types::FromSqlError::Other(error.into())
                        })
                    })
                    .transpose()?;
                Ok(ContextEntryMetadata {
                    author_worker,
                    version: row.get::<_, i64>(1)? as u64,
                    updated_at: time(row.get::<_, i64>(2)?),
                })
            })
            .optional()?;
        let Some(metadata) = metadata else {
            return Ok(None);
        };
        let mut acc = fold_metadata(init, &metadata);
        let mut statement = self.connection.prepare_cached(
            "SELECT value_chunk
             FROM entry_value_chunks
             WHERE scope = ?1 AND key = ?2 AND entry_version = ?3
             ORDER BY chunk_index",
        )?;
        let mut saw_chunk = false;
        {
            let mut rows = statement.query(params![scope_key, key, metadata.version as i64])?;
            while let Some(row) = rows.next()? {
                saw_chunk = true;
                let chunk = row.get_ref(0)?.as_str()?;
                acc = fold_chunk(acc, chunk);
            }
        }
        if !saw_chunk {
            let value = self
                .connection
                .prepare_cached(
                    "SELECT value FROM entries
                     WHERE scope = ?1 AND key = ?2",
                )?
                .query_row(params![scope_key, key], |row| row.get::<_, String>(0))
                .optional()?;
            if let Some(value) = value.filter(|value| !value.is_empty()) {
                acc = fold_chunk(acc, &value);
            }
        }
        Ok(Some(acc))
    }


    pub fn fold_entry_chunk_streams<T>(
        &self,
        scope: ContextScope,
        init: T,
        mut fold_entry: impl FnMut(T, &str, &ContextEntryMetadata) -> T,
        mut fold_chunk: impl FnMut(T, &str) -> T,
    ) -> Result<T> {
        let scope_key = scope.storage_key();
        let has_chunks: bool = self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM entry_value_chunks WHERE scope = ?1 LIMIT 1)",
            params![scope_key],
            |row| row.get(0),
        )?;
        if !has_chunks {
            return self.fold_borrowed_entries(scope, init, |acc, key, metadata, value| {
                let acc = fold_entry(acc, key, metadata);
                if value.is_empty() {
                    acc
                } else {
                    fold_chunk(acc, value)
                }
            });
        }
        let _read_snapshot = ReadSnapshot::begin(&self.connection)?;
        let mut entries_statement = self.connection.prepare_cached(
            "SELECT key, author_worker, version, updated_at
             FROM entries INDEXED BY entries_scope_preview
             WHERE scope = ?1 ORDER BY key",
        )?;
        let mut chunks_statement = self.connection.prepare_cached(
            "SELECT value_chunk
             FROM entry_value_chunks
             WHERE scope = ?1 AND key = ?2 AND entry_version = ?3
             ORDER BY chunk_index",
        )?;
        let mut value_statement = self
            .connection
            .prepare_cached("SELECT value FROM entries WHERE scope = ?1 AND key = ?2")?;
        let mut entry_rows = entries_statement.query(params![scope_key])?;
        let mut acc = init;
        while let Some(row) = entry_rows.next()? {
            let key = row.get_ref(0)?.as_str()?.to_owned();
            let author_worker = row
                .get::<_, Option<String>>(1)?
                .map(|worker| {
                    worker.parse().map_err(|error: uuid::Error| {
                        rusqlite::types::FromSqlError::Other(error.into())
                    })
                })
                .transpose()?;
            let metadata = ContextEntryMetadata {
                author_worker,
                version: row.get::<_, i64>(2)? as u64,
                updated_at: time(row.get::<_, i64>(3)?),
            };
            acc = fold_entry(acc, &key, &metadata);
            let mut saw_chunk = false;
            {
                let mut chunk_rows =
                    chunks_statement.query(params![scope_key, key, metadata.version as i64])?;
                while let Some(row) = chunk_rows.next()? {
                    saw_chunk = true;
                    let chunk = row.get_ref(0)?.as_str()?;
                    acc = fold_chunk(acc, chunk);
                }
            }
            if !saw_chunk {
                let value = value_statement
                    .query_row(params![scope_key, key], |row| row.get::<_, String>(0))
                    .optional()?;
                if let Some(value) = value.filter(|value| !value.is_empty()) {
                    acc = fold_chunk(acc, &value);
                }
            }
        }
        Ok(acc)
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


    pub fn fold_borrowed_entries<T>(
        &self,
        scope: ContextScope,
        init: T,
        mut fold: impl FnMut(T, &str, &ContextEntryMetadata, &str) -> T,
    ) -> Result<T> {
        let mut statement = self.connection.prepare_cached(
            "SELECT key, value, author_worker, version, updated_at
             FROM entries WHERE scope = ?1 ORDER BY key",
        )?;
        let mut rows = statement.query(params![scope.storage_key()])?;
        let mut acc = init;
        while let Some(row) = rows.next()? {
            let author_worker = row
                .get::<_, Option<String>>(2)?
                .map(|worker| {
                    worker.parse().map_err(|error: uuid::Error| {
                        rusqlite::types::FromSqlError::Other(error.into())
                    })
                })
                .transpose()?;
            let metadata = ContextEntryMetadata {
                author_worker,
                version: row.get::<_, i64>(3)? as u64,
                updated_at: time(row.get::<_, i64>(4)?),
            };
            let key = row.get_ref(0)?.as_str()?;
            let value = row.get_ref(1)?.as_str()?;
            acc = fold(acc, key, &metadata, value);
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


    pub fn fold_handoff_chunk_streams<T>(
        &self,
        scope: ContextScope,
        limit: usize,
        init: T,
        mut fold_handoff: impl FnMut(T, &HandoffStreamMetadata) -> T,
        mut fold_chunk: impl FnMut(T, &str) -> T,
    ) -> Result<T> {
        let scope_key = scope.storage_key();
        let has_chunks: bool = self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM handoff_summary_chunks WHERE scope = ?1 LIMIT 1)",
            params![scope_key],
            |row| row.get(0),
        )?;
        if !has_chunks {
            return self.fold_handoffs(scope, limit, init, |acc, handoff| {
                let HandoffRecord {
                    worker,
                    summary,
                    changed_files,
                    branch,
                    verification_status,
                    open_questions,
                    updated_at,
                } = handoff;
                let metadata = HandoffStreamMetadata {
                    worker,
                    changed_files,
                    branch,
                    verification_status,
                    open_questions,
                    updated_at,
                };
                let acc = fold_handoff(acc, &metadata);
                if summary.is_empty() {
                    acc
                } else {
                    fold_chunk(acc, &summary)
                }
            });
        }

        let limit = limit.min(i64::MAX as usize) as i64;
        let _read_snapshot = ReadSnapshot::begin(&self.connection)?;
        let rows = {
            let mut statement = self.connection.prepare_cached(
                "SELECT worker, changed_files_json, branch, verification_status,
                        open_questions_json, updated_at, summary_revision
                 FROM handoffs INDEXED BY handoffs_scope_stream
                 WHERE scope = ?1
                 ORDER BY updated_at DESC, worker
                 LIMIT ?2",
            )?;
            statement
                .query_map(params![scope_key, limit], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, i64>(6)?,
                    ))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?
        };
        let mut acc = init;
        let mut chunks = self.connection.prepare_cached(
            "SELECT value_chunk
             FROM handoff_summary_chunks
             WHERE scope = ?1 AND worker = ?2 AND summary_revision = ?3
             ORDER BY chunk_index",
        )?;
        let mut fallback = self.connection.prepare_cached(
            "SELECT summary FROM handoffs
             WHERE scope = ?1 AND worker = ?2",
        )?;
        for (worker, files, branch, status, questions, updated_at, revision) in rows {
            let metadata = HandoffStreamMetadata {
                worker: parse_worker_id(worker.clone())?,
                changed_files: serde_json::from_str(&files)?,
                branch: branch.map(|branch| shared_text(&branch)),
                verification_status: parse_status(&status)?,
                open_questions: shared_texts(&serde_json::from_str::<Vec<String>>(&questions)?),
                updated_at: time(updated_at),
            };
            acc = fold_handoff(acc, &metadata);
            let mut saw_chunk = false;
            {
                let mut chunk_rows = chunks.query(params![scope_key, worker, revision])?;
                while let Some(row) = chunk_rows.next()? {
                    saw_chunk = true;
                    let chunk = row.get_ref(0)?.as_str()?;
                    acc = fold_chunk(acc, chunk);
                }
            }
            if !saw_chunk {
                let summary = fallback
                    .query_row(params![scope_key, worker], |row| row.get::<_, String>(0))
                    .optional()?;
                if let Some(summary) = summary.filter(|summary| !summary.is_empty()) {
                    acc = fold_chunk(acc, &summary);
                }
            }
        }
        Ok(acc)
    }


    pub fn ownership(&self, scope: ContextScope) -> Result<Vec<OwnershipRecord>> {
        self.fold_ownership(scope, Vec::new(), |mut ownership, record| {
            ownership.push(record);
            ownership
        })
    }


    pub fn fold_ownership_stream<T>(
        &self,
        scope: ContextScope,
        init: T,
        mut fold_record: impl FnMut(T, &OwnershipStreamRecord) -> T,
        mut fold_glob: impl FnMut(T, &str) -> T,
    ) -> Result<T> {
        let scope_key = scope.storage_key();
        let _read_snapshot = ReadSnapshot::begin(&self.connection)?;
        let mut owners_statement = self.connection.prepare_cached(
            "SELECT worker, worker_label, worktree_path, branch
             FROM ownership INDEXED BY ownership_scope_record
             WHERE scope = ?1 ORDER BY worker",
        )?;
        let mut glob_statement = self.connection.prepare_cached(
            "SELECT owned_glob
             FROM ownership_glob_values
             WHERE scope = ?1 AND worker = ?2
             ORDER BY glob_index",
        )?;
        let mut owner_rows = owners_statement.query(params![scope_key])?;
        let mut acc = init;
        while let Some(row) = owner_rows.next()? {
            let worker = row.get::<_, String>(0)?;
            let label = row.get::<_, String>(1)?;
            let worktree = row.get::<_, String>(2)?;
            let branch = row.get::<_, Option<String>>(3)?;
            let record = OwnershipStreamRecord {
                worker: parse_worker_id(worker.clone())?,
                label: WorkerLabel::new(label),
                worktree: PathBuf::from(worktree),
                branch: branch.map(|branch| shared_text(&branch)),
            };
            acc = fold_record(acc, &record);
            let mut glob_rows = glob_statement.query(params![scope_key, worker])?;
            while let Some(row) = glob_rows.next()? {
                let glob = row.get_ref(0)?;
                let glob = glob.as_str()?;
                acc = fold_glob(acc, glob);
            }
        }
        Ok(acc)
    }


    pub fn fold_ownership<T>(
        &self,
        scope: ContextScope,
        init: T,
        mut fold: impl FnMut(T, OwnershipRecord) -> T,
    ) -> Result<T> {
        let fold_ref = &mut fold;
        let (mut acc, current) = self.fold_ownership_stream(
            scope,
            (init, None::<OwnershipRecord>),
            |(mut acc, mut current), record| {
                let record = OwnershipRecord {
                    worker: record.worker,
                    label: record.label.clone(),
                    worktree: record.worktree.clone(),
                    branch: record.branch.clone(),
                    globs: Vec::new(),
                };
                if let Some(previous) = current.replace(record) {
                    acc = fold_ref(acc, previous);
                }
                (acc, current)
            },
            |(acc, mut current), glob| {
                if let Some(record) = current.as_mut() {
                    record.globs.push(shared_text(glob));
                }
                (acc, current)
            },
        )?;
        if let Some(record) = current {
            acc = fold(acc, record);
        }
        Ok(acc)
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
             FROM handoffs INDEXED BY handoffs_scope_preamble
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

}

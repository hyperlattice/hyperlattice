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

}

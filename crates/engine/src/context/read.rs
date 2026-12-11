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

    pub fn entry_summary(
        &self,
        scope: ContextScope,
        key: &str,
    ) -> Result<Option<ContextEntrySummary>> {
        validate_key(key)?;
        self.connection
            .prepare_cached(
                "SELECT key, author_worker, version, updated_at
                 FROM entries INDEXED BY entries_scope_summary
                 WHERE scope = ?1 AND key = ?2",
            )?
            .query_row(params![scope.storage_key(), key], entry_summary_row)
            .optional()
            .map_err(Into::into)
    }

    pub fn entries(&self, scope: ContextScope) -> Result<Vec<ContextEntry>> {
        self.fold_entries(scope, Vec::new(), |mut entries, entry| {
            entries.push(entry);
            entries
        })
    }

    pub fn entry_summaries(&self, scope: ContextScope) -> Result<Vec<ContextEntrySummary>> {
        self.fold_entry_summaries(scope, Vec::new(), |mut entries, entry| {
            entries.push(entry);
            entries
        })
    }

    pub fn fold_entry_summaries<T>(
        &self,
        scope: ContextScope,
        init: T,
        mut fold: impl FnMut(T, ContextEntrySummary) -> T,
    ) -> Result<T> {
        let mut statement = self.connection.prepare_cached(
            "SELECT key, author_worker, version, updated_at
             FROM entries INDEXED BY entries_scope_summary
             WHERE scope = ?1 ORDER BY key",
        )?;
        let mut rows = statement.query(params![scope.storage_key()])?;
        let mut acc = init;
        while let Some(row) = rows.next()? {
            acc = fold(acc, entry_summary_row(row)?);
        }
        Ok(acc)
    }

    pub(super) fn entry_page_projection<T>(
        &self,
        scope: ContextScope,
        prefix: Option<&str>,
        after: Option<&str>,
        limit: usize,
        columns: &str,
        row_mapper: fn(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Vec<T>> {
        if limit == 0 {
            return Err(invalid("entry page limit cannot be zero"));
        }
        let prefix = prefix.filter(|prefix| !prefix.is_empty());
        let upper = prefix.and_then(prefix_successor);
        let after_inside_prefix =
            after.is_some_and(|after| prefix.is_some_and(|prefix| after >= prefix));
        let mut sql = format!(
            "SELECT {columns}
             FROM entries INDEXED BY entries_scope_summary
             WHERE scope = ?1"
        );
        let mut bindings = vec![rusqlite::types::Value::from(scope.storage_key())];
        if let Some(prefix) = prefix.filter(|_| !after_inside_prefix) {
            sql.push_str(&format!(" AND key >= ?{}", bindings.len() + 1));
            bindings.push(prefix.to_owned().into());
        }
        if let Some(upper) = upper {
            sql.push_str(&format!(" AND key < ?{}", bindings.len() + 1));
            bindings.push(upper.into());
        }
        if let Some(after) = after {
            sql.push_str(&format!(" AND key > ?{}", bindings.len() + 1));
            bindings.push(after.to_owned().into());
        }
        sql.push_str(&format!(" ORDER BY key LIMIT ?{}", bindings.len() + 1));
        bindings.push((limit as i64).into());
        let mut statement = self.connection.prepare_cached(&sql)?;
        let rows = statement.query_map(params_from_iter(bindings), row_mapper)?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    pub fn entry_page(
        &self,
        scope: ContextScope,
        prefix: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ContextEntry>> {
        self.entry_page_projection(
            scope,
            prefix,
            after,
            limit,
            "key, value, author_worker, version, updated_at",
            entry_row,
        )
    }

    pub fn entry_summary_page(
        &self,
        scope: ContextScope,
        prefix: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ContextEntrySummary>> {
        self.entry_page_projection(
            scope,
            prefix,
            after,
            limit,
            "key, author_worker, version, updated_at",
            entry_summary_row,
        )
    }

    pub fn entry_summary_page_prefixes(
        &self,
        scope: ContextScope,
        prefixes: &[String],
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ContextEntrySummary>> {
        if limit == 0 {
            return Err(invalid("entry page limit cannot be zero"));
        }
        let unique: std::collections::BTreeSet<&str> =
            prefixes.iter().map(String::as_str).collect();
        for prefix in unique.iter().filter(|prefix| !prefix.is_empty()) {
            validate_key_prefix(prefix)?;
        }
        if unique.is_empty() {
            return Ok(Vec::new());
        }
        if unique.iter().any(|prefix| prefix.is_empty()) {
            return self.entry_summary_page(scope, None, after, limit);
        }
        let mut canonical = Vec::new();
        'prefixes: for prefix in unique.iter().copied() {
            for other in unique.iter().copied() {
                if other.len() < prefix.len() && prefix.starts_with(other) {
                    continue 'prefixes;
                }
            }
            canonical.push(prefix);
        }
        if canonical.len() == 1 {
            return self.entry_summary_page(scope, canonical.first().copied(), after, limit);
        }
        let _snapshot = ConsistentRead::begin(&self.connection)?;
        let mut selected = Vec::new();
        for prefix in canonical {
            selected.extend(self.entry_summary_page(scope, Some(prefix), after, limit)?);
            if selected.len() > limit {
                selected.sort_unstable_by(|left, right| left.key.cmp(&right.key));
                selected.truncate(limit);
            }
        }
        selected.sort_unstable_by(|left, right| left.key.cmp(&right.key));
        Ok(selected)
    }

    pub(super) fn entry_page_keys_and_prefixes_projection<T>(
        &self,
        scope: ContextScope,
        selection: EntryPageSelection<'_>,
        columns: &str,
        row_mapper: fn(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
        key_of: impl Fn(&T) -> &str,
    ) -> Result<Vec<T>> {
        let EntryPageSelection {
            keys,
            prefixes,
            after,
            limit,
        } = selection;
        if limit == 0 {
            return Err(invalid("entry page limit cannot be zero"));
        }
        let unique_keys: std::collections::BTreeSet<&str> =
            keys.iter().map(String::as_str).collect();
        let unique_prefixes: std::collections::BTreeSet<&str> =
            prefixes.iter().map(String::as_str).collect();
        for key in &unique_keys {
            validate_key(key)?;
        }
        for prefix in unique_prefixes.iter().filter(|prefix| !prefix.is_empty()) {
            validate_key_prefix(prefix)?;
        }
        if unique_keys.is_empty() && unique_prefixes.is_empty() {
            return Ok(Vec::new());
        }
        if unique_prefixes.iter().any(|prefix| prefix.is_empty()) {
            return self.entry_page_projection(scope, None, after, limit, columns, row_mapper);
        }
        let mut canonical = Vec::new();
        'prefixes: for prefix in unique_prefixes.iter().copied() {
            for other in unique_prefixes.iter().copied() {
                if other.len() < prefix.len() && prefix.starts_with(other) {
                    continue 'prefixes;
                }
            }
            canonical.push(prefix);
        }
        let mut selected = Vec::new();
        if !unique_keys.is_empty() {
            let mut exact_statement = self.connection.prepare_cached(&format!(
                "SELECT {columns}
                 FROM entries INDEXED BY entries_scope_summary
                 WHERE scope = ?1 AND key = ?2"
            ))?;
            for key in unique_keys {
                if after.is_some_and(|after| key <= after) {
                    continue;
                }
                if let Some(entry) = exact_statement
                    .query_row(params![scope.storage_key(), key], row_mapper)
                    .optional()?
                {
                    selected.push(entry);
                }
            }
        }
        for prefix in canonical {
            selected.extend(self.entry_page_projection(
                scope,
                Some(prefix),
                after,
                limit,
                columns,
                row_mapper,
            )?);
            if selected.len() > limit {
                selected.sort_unstable_by(|left, right| key_of(left).cmp(key_of(right)));
                selected.dedup_by(|right, left| key_of(right) == key_of(left));
                selected.truncate(limit);
            }
        }
        selected.sort_unstable_by(|left, right| key_of(left).cmp(key_of(right)));
        selected.dedup_by(|right, left| key_of(right) == key_of(left));
        selected.truncate(limit);
        Ok(selected)
    }

    pub fn entry_page_keys_and_prefixes(
        &self,
        scope: ContextScope,
        keys: &[String],
        prefixes: &[String],
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ContextEntry>> {
        let _snapshot = ConsistentRead::begin(&self.connection)?;
        let summaries = self.entry_page_keys_and_prefixes_projection(
            scope,
            EntryPageSelection {
                keys,
                prefixes,
                after,
                limit,
            },
            "key, author_worker, version, updated_at",
            entry_summary_row,
            |entry| entry.key.as_ref(),
        )?;
        if summaries.is_empty() {
            return Ok(Vec::new());
        }
        let mut statement = self.connection.prepare_cached(
            "SELECT key, value, author_worker, version, updated_at
             FROM entries INDEXED BY entries_scope_summary
             WHERE scope = ?1 AND key = ?2",
        )?;
        let mut entries = Vec::with_capacity(summaries.len());
        for summary in summaries {
            if let Some(entry) = statement
                .query_row(
                    params![scope.storage_key(), summary.key.as_ref()],
                    entry_row,
                )
                .optional()?
            {
                entries.push(entry);
            }
        }
        Ok(entries)
    }

    pub fn entry_page_prefixes(
        &self,
        scope: ContextScope,
        prefixes: &[String],
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ContextEntry>> {
        self.entry_page_keys_and_prefixes(scope, &[], prefixes, after, limit)
    }

    pub fn entry_summary_page_keys_and_prefixes(
        &self,
        scope: ContextScope,
        keys: &[String],
        prefixes: &[String],
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ContextEntrySummary>> {
        let _snapshot = ConsistentRead::begin(&self.connection)?;
        self.entry_page_keys_and_prefixes_projection(
            scope,
            EntryPageSelection {
                keys,
                prefixes,
                after,
                limit,
            },
            "key, author_worker, version, updated_at",
            entry_summary_row,
            |entry| entry.key.as_ref(),
        )
    }

    pub fn count_entry_keys_and_prefixes(
        &self,
        scope: ContextScope,
        keys: &[String],
        prefixes: &[String],
    ) -> Result<u64> {
        let unique_keys: std::collections::BTreeSet<&str> =
            keys.iter().map(String::as_str).collect();
        let unique_prefixes: std::collections::BTreeSet<&str> =
            prefixes.iter().map(String::as_str).collect();
        for key in &unique_keys {
            validate_key(key)?;
        }
        for prefix in unique_prefixes.iter().filter(|prefix| !prefix.is_empty()) {
            validate_key_prefix(prefix)?;
        }
        if unique_keys.is_empty() && unique_prefixes.is_empty() {
            return Ok(0);
        }
        if unique_prefixes.iter().any(|prefix| prefix.is_empty()) {
            let count: i64 = self.connection.query_row(
                "SELECT COUNT(*) FROM entries INDEXED BY entries_scope_summary WHERE scope = ?1",
                params![scope.storage_key()],
                |row| row.get(0),
            )?;
            return Ok(count as u64);
        }
        let mut canonical = Vec::new();
        'prefixes: for prefix in unique_prefixes.iter().copied() {
            for other in unique_prefixes.iter().copied() {
                if other.len() < prefix.len() && prefix.starts_with(other) {
                    continue 'prefixes;
                }
            }
            canonical.push(prefix);
        }
        let _snapshot = ConsistentRead::begin(&self.connection)?;
        let mut total = 0_u64;
        let mut exact_statement = self.connection.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM entries INDEXED BY entries_scope_summary WHERE scope = ?1 AND key = ?2)",
        )?;
        for key in unique_keys {
            if canonical.iter().any(|prefix| key.starts_with(prefix)) {
                continue;
            }
            if exact_statement.query_row(params![scope.storage_key(), key], |row| {
                row.get::<_, bool>(0)
            })? {
                total += 1;
            }
        }
        drop(exact_statement);
        for prefix in canonical {
            let upper = prefix_successor(prefix);
            let mut sql = String::from(
                "SELECT COUNT(*) FROM entries INDEXED BY entries_scope_summary
                 WHERE scope = ?1 AND key >= ?2",
            );
            let mut bindings = vec![
                rusqlite::types::Value::from(scope.storage_key()),
                rusqlite::types::Value::from(prefix.to_owned()),
            ];
            if let Some(upper) = upper {
                sql.push_str(&format!(" AND key < ?{}", bindings.len() + 1));
                bindings.push(upper.into());
            }
            let mut statement = self.connection.prepare_cached(&sql)?;
            let count: i64 = statement.query_row(params_from_iter(bindings), |row| row.get(0))?;
            total += count as u64;
        }
        Ok(total)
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

    pub fn stats(&self, scope: ContextScope) -> Result<ContextStats> {
        let (entries, handoffs, ownership, latest_sequence, has_brief) =
            self.connection.query_row(
                "SELECT
                (SELECT COUNT(*) FROM entries INDEXED BY entries_key_versions WHERE scope = ?1),
                (SELECT COUNT(*) FROM handoffs INDEXED BY handoffs_scope_count WHERE scope = ?1),
                (SELECT COUNT(*) FROM ownership INDEXED BY ownership_scope_count WHERE scope = ?1),
                COALESCE((SELECT MAX(id) FROM context_events INDEXED BY context_events_scope_id WHERE scope = ?1), 0),
                EXISTS(SELECT 1 FROM briefs WHERE scope = ?1)",
                params![scope.storage_key()],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, bool>(4)?,
                    ))
                },
            )?;
        Ok(ContextStats {
            entries: entries as u64,
            handoffs: handoffs as u64,
            ownership: ownership as u64,
            latest_sequence: latest_sequence as u64,
            has_brief,
        })
    }

    pub fn updates_since(
        &self,
        scope: ContextScope,
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
        if after_sequence > i64::MAX as u64 {
            return Ok(Vec::new());
        }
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
}

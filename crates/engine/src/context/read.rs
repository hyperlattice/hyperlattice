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

    pub fn fold_handoffs<T>(
        &self,
        scope: ContextScope,
        limit: usize,
        init: T,
        mut fold: impl FnMut(T, HandoffRecord) -> T,
    ) -> Result<T> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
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
            let open_questions: Vec<String> = serde_json::from_str(&questions)?;
            acc = fold(
                acc,
                HandoffRecord {
                    worker: parse_worker_id(worker)?,
                    summary: shared_text(&summary),
                    changed_files: serde_json::from_str(&files)?,
                    branch: branch.map(|branch| shared_text(&branch)),
                    verification_status: parse_status(&status)?,
                    open_questions: shared_texts(&open_questions),
                    updated_at: time(updated_at),
                },
            );
        }
        Ok(acc)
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
            update_row,
        )?;
        rows.map(|row| decode_update(scope, row?)).collect()
    }

    pub fn updates_since_kind(
        &self,
        scope: ContextScope,
        kind: ContextUpdateKind,
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT id, kind, key, worker, updated_at
             FROM context_events INDEXED BY context_events_scope_kind_id
             WHERE scope = ?1 AND kind = ?2 AND id > ?3
             ORDER BY id
             LIMIT ?4",
        )?;
        let rows = statement.query_map(
            params![
                scope.storage_key(),
                kind.slug(),
                after_sequence as i64,
                limit as i64
            ],
            update_row,
        )?;
        rows.map(|row| decode_update(scope, row?)).collect()
    }

    pub fn updates_since_kinds(
        &self,
        scope: ContextScope,
        kinds: &[ContextUpdateKind],
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
        let unique: std::collections::BTreeSet<ContextUpdateKind> = kinds.iter().copied().collect();
        if unique.is_empty() {
            return Ok(Vec::new());
        }
        if unique.len() == 1 {
            return self.updates_since_kind(
                scope,
                *unique.iter().next().expect("one unique kind"),
                after_sequence,
                limit,
            );
        }
        let _snapshot = ConsistentRead::begin(&self.connection)?;
        let mut selected = Vec::new();
        for kind in unique {
            selected.extend(self.updates_since_kind(scope, kind, after_sequence, limit)?);
            if selected.len() > limit {
                selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
                selected.truncate(limit);
            }
        }
        selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
        Ok(selected)
    }

    pub fn coalesced_updates_since_kinds(
        &self,
        scope: ContextScope,
        kinds: &[ContextUpdateKind],
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
        let unique: std::collections::BTreeSet<ContextUpdateKind> = kinds.iter().copied().collect();
        if unique.is_empty() {
            return Ok(Vec::new());
        }
        if unique.len() == 1 {
            return self.coalesced_updates_since_kind(
                scope,
                *unique.iter().next().expect("one unique kind"),
                after_sequence,
                limit,
            );
        }
        let _snapshot = ConsistentRead::begin(&self.connection)?;
        let mut selected = Vec::new();
        for kind in unique {
            selected.extend(self.coalesced_updates_since_kind(
                scope,
                kind,
                after_sequence,
                limit,
            )?);
            if selected.len() > limit {
                selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
                selected.truncate(limit);
            }
        }
        selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
        Ok(selected)
    }

    pub fn entry_updates_since(
        &self,
        scope: ContextScope,
        key: &str,
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
        validate_key(key)?;
        let mut statement = self.connection.prepare_cached(
            "SELECT id, kind, key, worker, updated_at
             FROM context_events INDEXED BY context_events_scope_key_id
             WHERE scope = ?1 AND key = ?2 AND kind = 'entry' AND id > ?3
             ORDER BY id
             LIMIT ?4",
        )?;
        let rows = statement.query_map(
            params![
                scope.storage_key(),
                key,
                after_sequence as i64,
                limit as i64
            ],
            update_row,
        )?;
        rows.map(|row| decode_update(scope, row?)).collect()
    }

    pub fn coalesced_entry_updates_since(
        &self,
        scope: ContextScope,
        key: &str,
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
        validate_key(key)?;
        let mut statement = self.connection.prepare_cached(
            "SELECT e.id, e.kind, e.key, e.worker, e.updated_at
             FROM context_latest_events latest
             JOIN context_events e ON e.id = latest.id
             WHERE latest.scope = ?1
                AND latest.kind = 'entry'
                AND latest.subject_key = ?2
                AND latest.subject_worker = ''
                AND latest.id > ?3
             ORDER BY e.id
             LIMIT ?4",
        )?;
        let rows = statement.query_map(
            params![
                scope.storage_key(),
                key,
                after_sequence as i64,
                limit as i64
            ],
            update_row,
        )?;
        rows.map(|row| decode_update(scope, row?)).collect()
    }

    pub fn entry_updates_since_keys(
        &self,
        scope: ContextScope,
        keys: &[String],
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
        let mut unique = std::collections::BTreeSet::new();
        for key in keys {
            validate_key(key)?;
            unique.insert(key.as_str());
        }
        if unique.is_empty() {
            return Ok(Vec::new());
        }
        if unique.len() == 1 {
            return self.entry_updates_since(
                scope,
                unique.iter().next().expect("one unique key"),
                after_sequence,
                limit,
            );
        }
        let _snapshot = ConsistentRead::begin(&self.connection)?;
        let mut selected = Vec::new();
        for key in unique {
            selected.extend(self.entry_updates_since(scope, key, after_sequence, limit)?);
            if selected.len() > limit {
                selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
                selected.truncate(limit);
            }
        }
        selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
        Ok(selected)
    }

    pub fn coalesced_entry_updates_since_keys(
        &self,
        scope: ContextScope,
        keys: &[String],
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
        let mut unique = std::collections::BTreeSet::new();
        for key in keys {
            validate_key(key)?;
            unique.insert(key.as_str());
        }
        if unique.is_empty() {
            return Ok(Vec::new());
        }
        if unique.len() == 1 {
            return self.coalesced_entry_updates_since(
                scope,
                unique.iter().next().expect("one unique key"),
                after_sequence,
                limit,
            );
        }
        let _snapshot = ConsistentRead::begin(&self.connection)?;
        let mut selected = Vec::new();
        for key in unique {
            selected.extend(self.coalesced_entry_updates_since(
                scope,
                key,
                after_sequence,
                limit,
            )?);
            if selected.len() > limit {
                selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
                selected.truncate(limit);
            }
        }
        selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
        Ok(selected)
    }

    pub fn worker_updates_since(
        &self,
        scope: ContextScope,
        kind: ContextUpdateKind,
        worker: WorkerId,
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
        validate_worker_update_kind(kind)?;
        let mut statement = self.connection.prepare_cached(
            "SELECT id, kind, key, worker, updated_at
             FROM context_events INDEXED BY context_events_scope_worker_id
             WHERE scope = ?1 AND worker = ?2 AND kind = ?3 AND id > ?4
             ORDER BY id
             LIMIT ?5",
        )?;
        let rows = statement.query_map(
            params![
                scope.storage_key(),
                worker.to_string(),
                kind.slug(),
                after_sequence as i64,
                limit as i64
            ],
            update_row,
        )?;
        rows.map(|row| decode_update(scope, row?)).collect()
    }

    pub fn coalesced_worker_updates_since(
        &self,
        scope: ContextScope,
        kind: ContextUpdateKind,
        worker: WorkerId,
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
        validate_worker_update_kind(kind)?;
        let mut statement = self.connection.prepare_cached(
            "SELECT e.id, e.kind, e.key, e.worker, e.updated_at
             FROM context_latest_events latest
             JOIN context_events e ON e.id = latest.id
             WHERE latest.scope = ?1
                AND latest.kind = ?2
                AND latest.subject_key = ''
                AND latest.subject_worker = ?3
                AND latest.id > ?4
             ORDER BY e.id
             LIMIT ?5",
        )?;
        let rows = statement.query_map(
            params![
                scope.storage_key(),
                kind.slug(),
                worker.to_string(),
                after_sequence as i64,
                limit as i64
            ],
            update_row,
        )?;
        rows.map(|row| decode_update(scope, row?)).collect()
    }

    pub fn updates_since_workers(
        &self,
        scope: ContextScope,
        kind: ContextUpdateKind,
        workers: &[WorkerId],
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
        validate_worker_update_kind(kind)?;
        let unique: std::collections::BTreeSet<WorkerId> = workers.iter().copied().collect();
        if unique.is_empty() {
            return Ok(Vec::new());
        }
        if unique.len() == 1 {
            return self.worker_updates_since(
                scope,
                kind,
                *unique.iter().next().expect("one unique worker"),
                after_sequence,
                limit,
            );
        }
        let _snapshot = ConsistentRead::begin(&self.connection)?;
        let mut selected = Vec::new();
        for worker in unique {
            selected.extend(self.worker_updates_since(
                scope,
                kind,
                worker,
                after_sequence,
                limit,
            )?);
            if selected.len() > limit {
                selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
                selected.truncate(limit);
            }
        }
        selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
        Ok(selected)
    }

    pub fn coalesced_updates_since_workers(
        &self,
        scope: ContextScope,
        kind: ContextUpdateKind,
        workers: &[WorkerId],
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
        validate_worker_update_kind(kind)?;
        let unique: std::collections::BTreeSet<WorkerId> = workers.iter().copied().collect();
        if unique.is_empty() {
            return Ok(Vec::new());
        }
        if unique.len() == 1 {
            return self.coalesced_worker_updates_since(
                scope,
                kind,
                *unique.iter().next().expect("one unique worker"),
                after_sequence,
                limit,
            );
        }
        let _snapshot = ConsistentRead::begin(&self.connection)?;
        let mut selected = Vec::new();
        for worker in unique {
            selected.extend(self.coalesced_worker_updates_since(
                scope,
                kind,
                worker,
                after_sequence,
                limit,
            )?);
            if selected.len() > limit {
                selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
                selected.truncate(limit);
            }
        }
        selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
        Ok(selected)
    }

    pub fn updates_since_worker_kinds(
        &self,
        scope: ContextScope,
        kinds: &[ContextUpdateKind],
        workers: &[WorkerId],
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
        let unique_kinds: std::collections::BTreeSet<ContextUpdateKind> =
            kinds.iter().copied().collect();
        let unique_workers: std::collections::BTreeSet<WorkerId> =
            workers.iter().copied().collect();
        for kind in &unique_kinds {
            validate_worker_update_kind(*kind)?;
        }
        if unique_kinds.is_empty() || unique_workers.is_empty() {
            return Ok(Vec::new());
        }
        if unique_kinds.len() == 1 {
            return self.updates_since_workers(
                scope,
                *unique_kinds.iter().next().expect("one unique kind"),
                workers,
                after_sequence,
                limit,
            );
        }
        let _snapshot = ConsistentRead::begin(&self.connection)?;
        let mut selected = Vec::new();
        for kind in unique_kinds {
            for worker in &unique_workers {
                selected.extend(self.worker_updates_since(
                    scope,
                    kind,
                    *worker,
                    after_sequence,
                    limit,
                )?);
                if selected.len() > limit {
                    selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
                    selected.truncate(limit);
                }
            }
        }
        selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
        Ok(selected)
    }

    pub fn coalesced_updates_since_worker_kinds(
        &self,
        scope: ContextScope,
        kinds: &[ContextUpdateKind],
        workers: &[WorkerId],
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
        let unique_kinds: std::collections::BTreeSet<ContextUpdateKind> =
            kinds.iter().copied().collect();
        let unique_workers: std::collections::BTreeSet<WorkerId> =
            workers.iter().copied().collect();
        for kind in &unique_kinds {
            validate_worker_update_kind(*kind)?;
        }
        if unique_kinds.is_empty() || unique_workers.is_empty() {
            return Ok(Vec::new());
        }
        if unique_kinds.len() == 1 {
            return self.coalesced_updates_since_workers(
                scope,
                *unique_kinds.iter().next().expect("one unique kind"),
                workers,
                after_sequence,
                limit,
            );
        }
        let _snapshot = ConsistentRead::begin(&self.connection)?;
        let mut selected = Vec::new();
        for kind in unique_kinds {
            for worker in &unique_workers {
                selected.extend(self.coalesced_worker_updates_since(
                    scope,
                    kind,
                    *worker,
                    after_sequence,
                    limit,
                )?);
                if selected.len() > limit {
                    selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
                    selected.truncate(limit);
                }
            }
        }
        selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
        Ok(selected)
    }

    pub(super) fn entry_keys_in_prefix(
        &self,
        scope: ContextScope,
        prefix: &str,
    ) -> Result<Vec<String>> {
        let upper = update_prefix_successor(prefix);
        let mut sql = String::from(
            "SELECT subject_key FROM context_latest_events
             WHERE scope = ?1 AND kind = 'entry' AND subject_worker = '' AND subject_key >= ?2",
        );
        let mut bindings = vec![
            rusqlite::types::Value::from(scope.storage_key()),
            rusqlite::types::Value::from(prefix.to_owned()),
        ];
        if let Some(upper) = upper {
            sql.push_str(&format!(" AND subject_key < ?{}", bindings.len() + 1));
            bindings.push(upper.into());
        }
        sql.push_str(" ORDER BY subject_key");
        let mut statement = self.connection.prepare_cached(&sql)?;
        let rows =
            statement.query_map(params_from_iter(bindings), |row| row.get::<_, String>(0))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    pub fn entry_updates_since_prefix(
        &self,
        scope: ContextScope,
        prefix: &str,
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
        if prefix.is_empty() {
            return self.updates_since_kind(scope, ContextUpdateKind::Entry, after_sequence, limit);
        }
        validate_key_prefix(prefix)?;
        let _snapshot = ConsistentRead::begin(&self.connection)?;
        let keys = self.entry_keys_in_prefix(scope, prefix)?;
        let mut selected = Vec::new();
        for key in keys {
            selected.extend(self.entry_updates_since(scope, &key, after_sequence, limit)?);
            if selected.len() > limit {
                selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
                selected.truncate(limit);
            }
        }
        selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
        Ok(selected)
    }

    pub fn coalesced_entry_updates_since_prefix(
        &self,
        scope: ContextScope,
        prefix: &str,
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
        if prefix.is_empty() {
            return self.coalesced_updates_since_kind(
                scope,
                ContextUpdateKind::Entry,
                after_sequence,
                limit,
            );
        }
        validate_key_prefix(prefix)?;
        let upper = update_prefix_successor(prefix);
        let mut sql = String::from(
            "SELECT e.id, e.kind, e.key, e.worker, e.updated_at
             FROM context_latest_events latest
             JOIN context_events e ON e.id = latest.id
             WHERE latest.scope = ?1
                AND latest.kind = 'entry'
                AND latest.subject_worker = ''
                AND latest.id > ?2
                AND latest.subject_key >= ?3",
        );
        let mut bindings = vec![
            rusqlite::types::Value::from(scope.storage_key()),
            rusqlite::types::Value::from(after_sequence as i64),
            rusqlite::types::Value::from(prefix.to_owned()),
        ];
        if let Some(upper) = upper {
            sql.push_str(&format!(
                " AND latest.subject_key < ?{}",
                bindings.len() + 1
            ));
            bindings.push(upper.into());
        }
        sql.push_str(&format!(" ORDER BY e.id LIMIT ?{}", bindings.len() + 1));
        bindings.push((limit as i64).into());
        let mut statement = self.connection.prepare_cached(&sql)?;
        let rows = statement.query_map(params_from_iter(bindings), update_row)?;
        rows.map(|row| decode_update(scope, row?)).collect()
    }

    pub fn entry_updates_since_prefixes(
        &self,
        scope: ContextScope,
        prefixes: &[String],
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
        let mut unique = std::collections::BTreeSet::new();
        for prefix in prefixes {
            unique.insert(prefix.as_str());
        }
        if unique.is_empty() {
            return Ok(Vec::new());
        }
        for prefix in unique.iter().filter(|prefix| !prefix.is_empty()) {
            validate_key_prefix(prefix)?;
        }
        if unique.iter().any(|prefix| prefix.is_empty()) {
            return self.updates_since_kind(scope, ContextUpdateKind::Entry, after_sequence, limit);
        }
        if unique.len() == 1 {
            return self.entry_updates_since_prefix(
                scope,
                unique.iter().next().expect("one unique prefix"),
                after_sequence,
                limit,
            );
        }
        let _snapshot = ConsistentRead::begin(&self.connection)?;
        let mut keys = std::collections::BTreeSet::new();
        for prefix in unique {
            keys.extend(self.entry_keys_in_prefix(scope, prefix)?);
        }
        let mut selected = Vec::new();
        for key in keys {
            selected.extend(self.entry_updates_since(scope, &key, after_sequence, limit)?);
            if selected.len() > limit {
                selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
                selected.truncate(limit);
            }
        }
        selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
        Ok(selected)
    }

    pub fn coalesced_entry_updates_since_prefixes(
        &self,
        scope: ContextScope,
        prefixes: &[String],
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
        let mut unique = std::collections::BTreeSet::new();
        for prefix in prefixes {
            unique.insert(prefix.as_str());
        }
        if unique.is_empty() {
            return Ok(Vec::new());
        }
        for prefix in unique.iter().filter(|prefix| !prefix.is_empty()) {
            validate_key_prefix(prefix)?;
        }
        if unique.iter().any(|prefix| prefix.is_empty()) {
            return self.coalesced_updates_since_kind(
                scope,
                ContextUpdateKind::Entry,
                after_sequence,
                limit,
            );
        }
        if unique.len() == 1 {
            return self.coalesced_entry_updates_since_prefix(
                scope,
                unique.iter().next().expect("one unique prefix"),
                after_sequence,
                limit,
            );
        }
        let _snapshot = ConsistentRead::begin(&self.connection)?;
        let mut keys = std::collections::BTreeSet::new();
        for prefix in unique {
            keys.extend(self.entry_keys_in_prefix(scope, prefix)?);
        }
        let mut selected = Vec::new();
        for key in keys {
            selected.extend(self.coalesced_entry_updates_since(
                scope,
                &key,
                after_sequence,
                limit,
            )?);
            if selected.len() > limit {
                selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
                selected.truncate(limit);
            }
        }
        selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
        Ok(selected)
    }

    pub fn entry_updates_since_keys_and_prefixes(
        &self,
        scope: ContextScope,
        keys: &[String],
        prefixes: &[String],
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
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
            return self.updates_since_kind(scope, ContextUpdateKind::Entry, after_sequence, limit);
        }
        if unique_prefixes.is_empty() {
            return self.entry_updates_since_keys(scope, keys, after_sequence, limit);
        }
        if unique_keys.is_empty() {
            return self.entry_updates_since_prefixes(scope, prefixes, after_sequence, limit);
        }
        let _snapshot = ConsistentRead::begin(&self.connection)?;
        let mut subjects: std::collections::BTreeSet<String> =
            unique_keys.iter().map(|key| (*key).to_owned()).collect();
        for prefix in unique_prefixes {
            subjects.extend(self.entry_keys_in_prefix(scope, prefix)?);
        }
        let mut selected = Vec::new();
        for key in subjects {
            selected.extend(self.entry_updates_since(scope, &key, after_sequence, limit)?);
            if selected.len() > limit {
                selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
                selected.truncate(limit);
            }
        }
        selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
        Ok(selected)
    }

    pub fn coalesced_entry_updates_since_keys_and_prefixes(
        &self,
        scope: ContextScope,
        keys: &[String],
        prefixes: &[String],
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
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
            return self.coalesced_updates_since_kind(
                scope,
                ContextUpdateKind::Entry,
                after_sequence,
                limit,
            );
        }
        if unique_prefixes.is_empty() {
            return self.coalesced_entry_updates_since_keys(scope, keys, after_sequence, limit);
        }
        if unique_keys.is_empty() {
            return self.coalesced_entry_updates_since_prefixes(
                scope,
                prefixes,
                after_sequence,
                limit,
            );
        }
        let _snapshot = ConsistentRead::begin(&self.connection)?;
        let mut subjects: std::collections::BTreeSet<String> =
            unique_keys.iter().map(|key| (*key).to_owned()).collect();
        for prefix in unique_prefixes {
            subjects.extend(self.entry_keys_in_prefix(scope, prefix)?);
        }
        let mut selected = Vec::new();
        for key in subjects {
            selected.extend(self.coalesced_entry_updates_since(
                scope,
                &key,
                after_sequence,
                limit,
            )?);
            if selected.len() > limit {
                selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
                selected.truncate(limit);
            }
        }
        selected.sort_unstable_by_key(|update: &ContextUpdate| update.sequence);
        Ok(selected)
    }

    pub fn coalesced_updates_since(
        &self,
        scope: ContextScope,
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
        self.coalesced_updates(scope, None, after_sequence, limit)
    }

    pub fn coalesced_updates_since_kind(
        &self,
        scope: ContextScope,
        kind: ContextUpdateKind,
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
        self.coalesced_updates(scope, Some(kind), after_sequence, limit)
    }

    pub(super) fn coalesced_updates(
        &self,
        scope: ContextScope,
        kind: Option<ContextUpdateKind>,
        after_sequence: u64,
        limit: usize,
    ) -> Result<Vec<ContextUpdate>> {
        let mut sql = String::from(
            "SELECT e.id, e.kind, e.key, e.worker, e.updated_at
             FROM (
                SELECT id, kind FROM context_latest_events
                WHERE scope = ?1 AND id > ?2",
        );
        let mut bindings = vec![
            rusqlite::types::Value::from(scope.storage_key()),
            rusqlite::types::Value::from(after_sequence as i64),
        ];
        if let Some(kind) = kind {
            sql.push_str(" AND kind = ?3");
            bindings.push(kind.slug().to_owned().into());
        }
        sql.push_str(&format!(
            " ORDER BY id LIMIT ?{}\n             ) latest
             JOIN context_events e ON e.id = latest.id
             ORDER BY e.id",
            bindings.len() + 1
        ));
        bindings.push((limit as i64).into());
        let mut statement = self.connection.prepare_cached(&sql)?;
        let rows = statement.query_map(params_from_iter(bindings), update_row)?;
        rows.map(|row| decode_update(scope, row?)).collect()
    }

    pub(super) fn count_rows(
        &self,
        sql: &str,
        bindings: Vec<rusqlite::types::Value>,
    ) -> Result<u64> {
        let mut statement = self.connection.prepare_cached(sql)?;
        let count: i64 = statement.query_row(params_from_iter(bindings), |row| row.get(0))?;
        Ok(count as u64)
    }

    pub(super) fn count_update_stream(
        &self,
        scope: ContextScope,
        table: &str,
        index: &str,
        kind: Option<ContextUpdateKind>,
        after_sequence: u64,
    ) -> Result<u64> {
        let mut sql =
            format!("SELECT COUNT(*) FROM {table} INDEXED BY {index} WHERE scope = ?1 AND id > ?2");
        let mut bindings = vec![
            rusqlite::types::Value::from(scope.storage_key()),
            rusqlite::types::Value::from(after_sequence as i64),
        ];
        if let Some(kind) = kind {
            sql.push_str(" AND kind = ?3");
            bindings.push(kind.slug().to_owned().into());
        }
        self.count_rows(&sql, bindings)
    }

    pub fn count_updates_since(&self, scope: ContextScope, after_sequence: u64) -> Result<u64> {
        self.count_update_stream(
            scope,
            "context_events",
            "context_events_scope_id",
            None,
            after_sequence,
        )
    }

    pub fn count_coalesced_updates_since(
        &self,
        scope: ContextScope,
        after_sequence: u64,
    ) -> Result<u64> {
        self.count_update_stream(
            scope,
            "context_latest_events",
            "context_latest_events_scope_id",
            None,
            after_sequence,
        )
    }

    pub fn count_updates_since_kinds(
        &self,
        scope: ContextScope,
        kinds: &[ContextUpdateKind],
        after_sequence: u64,
    ) -> Result<u64> {
        let unique: std::collections::BTreeSet<ContextUpdateKind> = kinds.iter().copied().collect();
        if unique.is_empty() {
            return Ok(0);
        }
        let _snapshot = ConsistentRead::begin(&self.connection)?;
        let mut total = 0;
        for kind in unique {
            total += self.count_update_stream(
                scope,
                "context_events",
                "context_events_scope_kind_id",
                Some(kind),
                after_sequence,
            )?;
        }
        Ok(total)
    }

    pub fn count_coalesced_updates_since_kinds(
        &self,
        scope: ContextScope,
        kinds: &[ContextUpdateKind],
        after_sequence: u64,
    ) -> Result<u64> {
        let unique: std::collections::BTreeSet<ContextUpdateKind> = kinds.iter().copied().collect();
        if unique.is_empty() {
            return Ok(0);
        }
        let _snapshot = ConsistentRead::begin(&self.connection)?;
        let mut total = 0;
        for kind in unique {
            total += self.count_update_stream(
                scope,
                "context_latest_events",
                "context_latest_events_scope_kind_id",
                Some(kind),
                after_sequence,
            )?;
        }
        Ok(total)
    }

    pub fn count_updates_since_worker_kinds(
        &self,
        scope: ContextScope,
        kinds: &[ContextUpdateKind],
        workers: &[WorkerId],
        after_sequence: u64,
    ) -> Result<u64> {
        let unique_kinds: std::collections::BTreeSet<ContextUpdateKind> =
            kinds.iter().copied().collect();
        let unique_workers: std::collections::BTreeSet<WorkerId> =
            workers.iter().copied().collect();
        for kind in &unique_kinds {
            validate_worker_update_kind(*kind)?;
        }
        if unique_kinds.is_empty() || unique_workers.is_empty() {
            return Ok(0);
        }
        let _snapshot = ConsistentRead::begin(&self.connection)?;
        let mut total = 0;
        for kind in unique_kinds {
            for worker in &unique_workers {
                total += self.count_rows(
                    "SELECT COUNT(*) FROM context_events INDEXED BY context_events_scope_worker_id
                     WHERE scope = ?1 AND worker = ?2 AND kind = ?3 AND id > ?4",
                    vec![
                        scope.storage_key().into(),
                        worker.to_string().into(),
                        kind.slug().to_owned().into(),
                        (after_sequence as i64).into(),
                    ],
                )?;
            }
        }
        Ok(total)
    }

    pub fn count_coalesced_updates_since_worker_kinds(
        &self,
        scope: ContextScope,
        kinds: &[ContextUpdateKind],
        workers: &[WorkerId],
        after_sequence: u64,
    ) -> Result<u64> {
        let unique_kinds: std::collections::BTreeSet<ContextUpdateKind> =
            kinds.iter().copied().collect();
        let unique_workers: std::collections::BTreeSet<WorkerId> =
            workers.iter().copied().collect();
        for kind in &unique_kinds {
            validate_worker_update_kind(*kind)?;
        }
        if unique_kinds.is_empty() || unique_workers.is_empty() {
            return Ok(0);
        }
        let _snapshot = ConsistentRead::begin(&self.connection)?;
        let mut total = 0;
        for kind in unique_kinds {
            for worker in &unique_workers {
                total += self.count_rows(
                    "SELECT COUNT(*) FROM context_latest_events
                     WHERE scope = ?1 AND kind = ?2 AND subject_key = ''
                       AND subject_worker = ?3 AND id > ?4",
                    vec![
                        scope.storage_key().into(),
                        kind.slug().to_owned().into(),
                        worker.to_string().into(),
                        (after_sequence as i64).into(),
                    ],
                )?;
            }
        }
        Ok(total)
    }

    pub(super) fn count_entry_update_key_streams(
        &self,
        scope: ContextScope,
        keys: &[String],
        prefixes: &[String],
        after_sequence: u64,
        coalesced: bool,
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
            return self.count_update_stream(
                scope,
                if coalesced {
                    "context_latest_events"
                } else {
                    "context_events"
                },
                if coalesced {
                    "context_latest_events_scope_kind_id"
                } else {
                    "context_events_scope_kind_id"
                },
                Some(ContextUpdateKind::Entry),
                after_sequence,
            );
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
        let mut total = 0;
        for key in unique_keys {
            if canonical.iter().any(|prefix| key.starts_with(prefix)) {
                continue;
            }
            total += if coalesced {
                self.count_rows(
                    "SELECT COUNT(*) FROM context_latest_events
                     WHERE scope = ?1 AND kind = 'entry' AND subject_key = ?2 AND id > ?3",
                    vec![
                        scope.storage_key().into(),
                        key.to_owned().into(),
                        (after_sequence as i64).into(),
                    ],
                )?
            } else {
                self.count_rows(
                    "SELECT COUNT(*) FROM context_events INDEXED BY context_events_scope_key_id
                     WHERE scope = ?1 AND key = ?2 AND kind = 'entry' AND id > ?3",
                    vec![
                        scope.storage_key().into(),
                        key.to_owned().into(),
                        (after_sequence as i64).into(),
                    ],
                )?
            };
        }
        for prefix in canonical {
            if coalesced {
                let upper = update_prefix_successor(prefix);
                let mut sql = String::from(
                    "SELECT COUNT(*) FROM context_latest_events
                     WHERE scope = ?1 AND kind = 'entry' AND subject_key >= ?2 AND id > ?3",
                );
                let mut bindings = vec![
                    rusqlite::types::Value::from(scope.storage_key()),
                    rusqlite::types::Value::from(prefix.to_owned()),
                    rusqlite::types::Value::from(after_sequence as i64),
                ];
                if let Some(upper) = upper {
                    sql.push_str(&format!(" AND subject_key < ?{}", bindings.len() + 1));
                    bindings.push(upper.into());
                }
                total += self.count_rows(&sql, bindings)?;
            } else {
                for key in self.entry_keys_in_prefix(scope, prefix)? {
                    total += self.count_rows(
                        "SELECT COUNT(*) FROM context_events INDEXED BY context_events_scope_key_id
                         WHERE scope = ?1 AND key = ?2 AND kind = 'entry' AND id > ?3",
                        vec![
                            scope.storage_key().into(),
                            key.into(),
                            (after_sequence as i64).into(),
                        ],
                    )?;
                }
            }
        }
        Ok(total)
    }

    pub fn count_entry_updates_since_keys_and_prefixes(
        &self,
        scope: ContextScope,
        keys: &[String],
        prefixes: &[String],
        after_sequence: u64,
    ) -> Result<u64> {
        self.count_entry_update_key_streams(scope, keys, prefixes, after_sequence, false)
    }

    pub fn count_coalesced_entry_updates_since_keys_and_prefixes(
        &self,
        scope: ContextScope,
        keys: &[String],
        prefixes: &[String],
        after_sequence: u64,
    ) -> Result<u64> {
        self.count_entry_update_key_streams(scope, keys, prefixes, after_sequence, true)
    }

    pub fn latest_sequence(&self, scope: ContextScope) -> Result<u64> {
        let sequence: Option<i64> = self.connection.query_row(
            "SELECT MAX(id) FROM context_events WHERE scope = ?1",
            params![scope.storage_key()],
            |row| row.get(0),
        )?;
        Ok(sequence.unwrap_or(0) as u64)
    }

    pub(super) fn preamble_brief(&self, scope: ContextScope) -> Result<Option<PreambleBrief>> {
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

    pub fn handoff_previews(
        &self,
        scope: ContextScope,
        limit: usize,
    ) -> Result<Vec<HandoffPreview>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut statement = self.connection.prepare_cached(
            "SELECT worker, worker_label, verification_status, summary_preview, updated_at
             FROM handoffs
             WHERE scope = ?1
             ORDER BY updated_at DESC, worker
             LIMIT ?2",
        )?;
        let rows = statement.query_map(params![scope.storage_key(), limit], |row| {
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

    pub(super) fn render_full_brief(
        &self,
        scope: ContextScope,
        output: &mut BoundedOutput,
    ) -> Result<()> {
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
        output.push(&sanitize_preamble_text(&goal));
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
                output.push(&sanitize_preamble_text(constraint));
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
                output.push(&sanitize_preamble_text(command));
                output.push("\n");
                if !output.is_open() {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

#![allow(unused_imports)]
use super::*;
use hl_core::WorkerLabel;
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use std::path::{Path, PathBuf};


pub(super) fn table_exists(connection: &Connection, table: &str) -> Result<bool> {
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            params![table],
            |row| row.get(0),
        )
        .map_err(Into::into)
}



pub(super) fn table_has_column(connection: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut statement = connection.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        if row.get::<_, String>(1)? == column {
            return Ok(true);
        }
    }
    Ok(false)
}



pub(super) fn migrate_context_schema(connection: &mut Connection) -> Result<()> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = transaction.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version >= 16 {
        transaction.commit()?;
        return Ok(());
    }
    migrate_step_11ee5e66(&transaction, version)?;
    migrate_step_3c31153b(&transaction, version)?;
    migrate_step_a981f196(&transaction, version)?;
    migrate_step_15fd2911(&transaction, version)?;
    migrate_step_90045424(&transaction, version)?;
    migrate_step_80766327(&transaction, version)?;
    migrate_step_1beb8ec2(&transaction, version)?;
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
    migrate_step_8e24a99d(&transaction, version)?;
    migrate_step_a76b3328(&transaction, version)?;
    migrate_step_1c82cf91(&transaction, version)?;
    migrate_step_b119daf6(&transaction, version)?;
    migrate_step_d76a0e64(&transaction, version)?;
    migrate_step_4a6c8bbb(&transaction, version)?;
    migrate_step_3a68e023(&transaction, version)?;
    migrate_step_c096862b(&transaction, version)?;
    transaction.pragma_update(None, "user_version", 16)?;
    transaction.commit()?;
    Ok(())
}

#[allow(unused_variables)]
fn migrate_step_11ee5e66(transaction: &Transaction<'_>, version: i64) -> Result<()> {
    if table_exists(transaction, "handoffs")? {
        if !table_has_column(transaction, "handoffs", "summary_preview")? {
            transaction.execute_batch(
                "ALTER TABLE handoffs ADD COLUMN summary_preview TEXT NOT NULL DEFAULT '';",
            )?;
        }
        if !table_has_column(transaction, "handoffs", "worker_label")? {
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
    Ok(())
}

#[allow(unused_variables)]
fn migrate_step_3c31153b(transaction: &Transaction<'_>, version: i64) -> Result<()> {
    if version < 11
        && table_exists(transaction, "ownership_glob_index")?
        && !table_has_column(transaction, "ownership_glob_index", "worktree_path")?
    {
        transaction.execute_batch(
            "ALTER TABLE ownership_glob_index ADD COLUMN worktree_path TEXT NOT NULL DEFAULT '';",
        )?;
    }
    Ok(())
}

#[allow(unused_variables)]
fn migrate_step_a981f196(transaction: &Transaction<'_>, version: i64) -> Result<()> {
    if table_exists(transaction, "ownership")? {
        if !table_has_column(transaction, "ownership", "worker_label")? {
            transaction.execute_batch(
                "ALTER TABLE ownership ADD COLUMN worker_label TEXT NOT NULL DEFAULT '';",
            )?;
        }
        if !table_has_column(transaction, "ownership", "owned_globs_preview")? {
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
    Ok(())
}

#[allow(unused_variables)]
fn migrate_step_15fd2911(transaction: &Transaction<'_>, version: i64) -> Result<()> {
    if table_exists(transaction, "entries")? {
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
    Ok(())
}

#[allow(unused_variables)]
fn migrate_step_90045424(transaction: &Transaction<'_>, version: i64) -> Result<()> {
    if table_exists(transaction, "context_events")? {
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
    Ok(())
}

#[allow(unused_variables)]
fn migrate_step_80766327(transaction: &Transaction<'_>, version: i64) -> Result<()> {
    if version < 3 && table_exists(transaction, "handoffs")? {
        transaction.execute_batch("DROP INDEX IF EXISTS handoffs_scope_preamble;")?;
    }
    Ok(())
}

#[allow(unused_variables)]
fn migrate_step_1beb8ec2(transaction: &Transaction<'_>, version: i64) -> Result<()> {
    if version < 5 && table_exists(transaction, "ownership")? {
        transaction.execute_batch("DROP INDEX IF EXISTS ownership_scope_preamble;")?;
    }
    Ok(())
}

#[allow(unused_variables)]
fn migrate_step_8e24a99d(transaction: &Transaction<'_>, version: i64) -> Result<()> {
    if table_exists(transaction, "ownership_glob_index")?
        && !table_has_column(transaction, "ownership_glob_index", "required_literal")?
    {
        transaction.execute_batch(
            "ALTER TABLE ownership_glob_index ADD COLUMN required_literal TEXT NOT NULL DEFAULT '';",
        )?;
    }
    Ok(())
}

#[allow(unused_variables)]
fn migrate_step_a76b3328(transaction: &Transaction<'_>, version: i64) -> Result<()> {
    if version < 13 && table_exists(transaction, "ownership")? {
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
                transaction,
                &scope,
                &worker,
                &canonical_worktree,
                &globs,
            )?;
        }
    }
    Ok(())
}

#[allow(unused_variables)]
fn migrate_step_1c82cf91(transaction: &Transaction<'_>, version: i64) -> Result<()> {
    if version < 7 && table_exists(transaction, "entries")? {
        if !table_has_column(transaction, "entries", "value_preview")? {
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
    Ok(())
}

#[allow(unused_variables)]
fn migrate_step_b119daf6(transaction: &Transaction<'_>, version: i64) -> Result<()> {
    if version < 9
        && table_exists(transaction, "briefs")?
        && !table_has_column(transaction, "briefs", "preamble_preview")?
    {
        transaction.execute_batch(
            "ALTER TABLE briefs ADD COLUMN preamble_preview TEXT NOT NULL DEFAULT '';",
        )?;
    }
    Ok(())
}

#[allow(unused_variables)]
fn migrate_step_d76a0e64(transaction: &Transaction<'_>, version: i64) -> Result<()> {
    if version < 12 && table_exists(transaction, "briefs")? {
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
            let preview = merged_brief_preamble_preview(transaction, &scope, &goal, None, None)?;
            transaction.execute(
                "UPDATE briefs SET preamble_preview = ?2 WHERE scope = ?1",
                params![scope, preview],
            )?;
        }
        if table_has_column(transaction, "briefs", "constraints_json")? {
            transaction.execute_batch(
                "ALTER TABLE briefs DROP COLUMN constraints_json;
                 ALTER TABLE briefs DROP COLUMN verification_json;",
            )?;
        }
    }
    Ok(())
}

#[allow(unused_variables)]
fn migrate_step_4a6c8bbb(transaction: &Transaction<'_>, version: i64) -> Result<()> {
    if version < 14 && table_exists(transaction, "entries")? {
        transaction.execute("DELETE FROM entry_value_chunks", [])?;
        let mut statement = transaction
            .prepare("SELECT scope, key, version, value FROM entries ORDER BY scope, key")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let scope = row.get::<_, String>(0)?;
            let key = row.get::<_, String>(1)?;
            let version = row.get::<_, i64>(2)? as u64;
            let value = row.get::<_, String>(3)?;
            if value.len() > ENTRY_VALUE_CHUNK_LEN {
                insert_entry_value_chunks(transaction, &scope, &key, version, &value)?;
            }
        }
    }
    Ok(())
}

#[allow(unused_variables)]
fn migrate_step_3a68e023(transaction: &Transaction<'_>, version: i64) -> Result<()> {
    if version < 15 && table_exists(transaction, "handoffs")? {
        if !table_has_column(transaction, "handoffs", "summary_revision")? {
            transaction.execute_batch(
                "ALTER TABLE handoffs ADD COLUMN summary_revision INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        transaction.execute_batch(
            "CREATE TRIGGER IF NOT EXISTS handoffs_summary_revision
            AFTER UPDATE OF summary ON handoffs
            BEGIN
                UPDATE handoffs SET summary_revision = summary_revision + 1
                WHERE scope = OLD.scope AND worker = OLD.worker;
            END;",
        )?;
        transaction.execute("DELETE FROM handoff_summary_chunks", [])?;
        let mut statement = transaction.prepare(
            "SELECT scope, worker, summary_revision, summary FROM handoffs ORDER BY scope, worker",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let scope = row.get::<_, String>(0)?;
            let worker = row.get::<_, String>(1)?;
            let revision = row.get::<_, i64>(2)? as u64;
            let summary = row.get::<_, String>(3)?;
            if summary.len() > ENTRY_VALUE_CHUNK_LEN {
                insert_handoff_summary_chunks(transaction, &scope, &worker, revision, &summary)?;
            }
        }
    }
    Ok(())
}

#[allow(unused_variables)]
fn migrate_step_c096862b(transaction: &Transaction<'_>, version: i64) -> Result<()> {
    if version < 16 && table_exists(transaction, "briefs")? {
        transaction.execute("DELETE FROM brief_goal_chunks", [])?;
        transaction.execute("DELETE FROM brief_item_chunks", [])?;
        {
            let mut statement =
                transaction.prepare("SELECT scope, goal FROM briefs ORDER BY scope")?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let scope = row.get::<_, String>(0)?;
                let goal = row.get::<_, String>(1)?;
                if goal.len() > ENTRY_VALUE_CHUNK_LEN {
                    insert_brief_goal_chunks(transaction, &scope, &goal)?;
                }
            }
        }
        if table_exists(transaction, "brief_items")? {
            let mut statement = transaction.prepare(
                "SELECT scope, kind, item_index, value FROM brief_items
                 ORDER BY scope, kind, item_index",
            )?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let scope = row.get::<_, String>(0)?;
                let kind = row.get::<_, String>(1)?;
                let item_index = row.get::<_, i64>(2)?;
                let value = row.get::<_, String>(3)?;
                if value.len() > ENTRY_VALUE_CHUNK_LEN {
                    insert_brief_item_chunks(transaction, &scope, &kind, item_index, &value)?;
                }
            }
        }
    }
    Ok(())
}


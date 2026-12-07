#![allow(unused_imports)]
use super::*;
use hl_core::WorkerLabel;
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use std::path::{Path, PathBuf};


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



pub(super) fn table_exists(connection: &Connection, table: &str) -> Result<bool> {
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            params![table],
            |row| row.get(0),
        )
        .map_err(Into::into)
}



pub(super) fn migrate_context_schema(connection: &mut Connection) -> Result<()> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = transaction.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version >= 5 {
        transaction.commit()?;
        return Ok(());
    }
    migrate_step_5c25fb58(&transaction, version)?;
    migrate_step_a981f196(&transaction, version)?;
    transaction.execute_batch(
        "CREATE TABLE IF NOT EXISTS ownership_glob_index (
            scope TEXT NOT NULL,
            root_component TEXT NOT NULL,
            worker TEXT NOT NULL,
            glob_index INTEGER NOT NULL,
            literal_prefix TEXT NOT NULL,
            PRIMARY KEY (scope, root_component, worker, glob_index)
        ) STRICT, WITHOUT ROWID;",
    )?;
    migrate_step_b55ac395(&transaction, version)?;
    migrate_step_61f830e7(&transaction, version)?;
    migrate_step_00b60956(&transaction, version)?;
    transaction.pragma_update(None, "user_version", 5)?;
    transaction.commit()?;
    Ok(())
}

#[allow(unused_variables)]
fn migrate_step_5c25fb58(transaction: &Transaction<'_>, version: i64) -> Result<()> {
    if version < 1 && table_exists(transaction, "handoffs")? {
        if !table_has_column(transaction, "handoffs", "summary_preview")? {
            transaction.execute_batch(
                "ALTER TABLE handoffs ADD COLUMN summary_preview TEXT NOT NULL DEFAULT '';",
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
fn migrate_step_a981f196(transaction: &Transaction<'_>, version: i64) -> Result<()> {
    if table_exists(transaction, "ownership")? {
        if !table_has_column(transaction, "ownership", "owned_globs_preview")? {
            transaction.execute_batch(
                "ALTER TABLE ownership ADD COLUMN owned_globs_preview TEXT NOT NULL DEFAULT '';",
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
fn migrate_step_b55ac395(transaction: &Transaction<'_>, version: i64) -> Result<()> {
    if version < 3 && table_exists(transaction, "ownership")? {
        transaction.execute("DELETE FROM ownership_glob_index", [])?;
        let keys: Vec<(String, String)> = {
            let mut statement = transaction
                .prepare("SELECT scope, worker FROM ownership ORDER BY scope, worker")?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        for (scope, worker) in keys {
            let globs_json: String = transaction.query_row(
                "SELECT owned_globs_json FROM ownership WHERE scope = ?1 AND worker = ?2",
                params![scope, worker],
                |row| row.get(0),
            )?;
            let globs: Vec<String> = serde_json::from_str(&globs_json)?;
            insert_ownership_index_rows(transaction, &scope, &worker, &globs)?;
        }
    }
    Ok(())
}

#[allow(unused_variables)]
fn migrate_step_61f830e7(transaction: &Transaction<'_>, version: i64) -> Result<()> {
    if version < 4 && table_exists(transaction, "entries")? {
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
fn migrate_step_00b60956(transaction: &Transaction<'_>, version: i64) -> Result<()> {
    if version < 5 && table_exists(transaction, "briefs")? {
        if !table_has_column(transaction, "briefs", "preamble_preview")? {
            transaction.execute_batch(
                "ALTER TABLE briefs ADD COLUMN preamble_preview TEXT NOT NULL DEFAULT '';",
            )?;
        }
        let scopes: Vec<String> = {
            let mut statement = transaction.prepare("SELECT scope FROM briefs ORDER BY scope")?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        for scope in scopes {
            let (goal, constraints_json, verification_json): (String, String, String) = transaction
                .query_row(
                    "SELECT goal, constraints_json, verification_json FROM briefs WHERE scope = ?1",
                    params![scope],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?;
            let constraints: Vec<String> = serde_json::from_str(&constraints_json)?;
            let verification_commands: Vec<String> = serde_json::from_str(&verification_json)?;
            let preview = brief_preamble_preview(&goal, &constraints, &verification_commands);
            transaction.execute(
                "UPDATE briefs SET preamble_preview = ?2 WHERE scope = ?1",
                params![scope, preview],
            )?;
        }
    }
    Ok(())
}


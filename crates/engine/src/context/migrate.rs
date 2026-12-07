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
    if version >= 2 {
        transaction.commit()?;
        return Ok(());
    }
    migrate_step_5c25fb58(&transaction, version)?;
    migrate_step_a981f196(&transaction, version)?;
    transaction.pragma_update(None, "user_version", 2)?;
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


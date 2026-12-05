use super::{AccountRef, Builder, Found, Source, title_from};
use chrono::DateTime;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn open(db: &Path) -> rusqlite::Result<Connection> {
    let connection = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(Duration::from_secs(2))?;
    Ok(connection)
}

pub(super) fn scan(account: &AccountRef, db: &Path, limit: usize) -> Vec<Found> {
    let read = || -> rusqlite::Result<Vec<Found>> {
        let connection = open(db)?;
        let mut statement = connection.prepare(
            "SELECT id, working_directory, title, last_activity_at FROM sessions \
             WHERE hidden = 0 ORDER BY last_activity_at DESC LIMIT ?1",
        )?;
        let rows = statement.query_map(params![limit as i64], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;
        Ok(rows
            .flatten()
            .filter_map(|(id, cwd, title, updated)| {
                Some(Found {
                    account: account.clone(),
                    title: title
                        .as_deref()
                        .and_then(title_from)
                        .unwrap_or_else(|| id.clone()),
                    cwd: PathBuf::from(cwd),
                    updated_at: DateTime::from_timestamp(updated, 0)?,
                    source_len: None,
                    source: Source::Devin {
                        db: db.to_owned(),
                        id: id.clone(),
                    },
                    native_id: id,
                })
            })
            .collect())
    };
    read().unwrap_or_default()
}

pub(super) fn load(db: &Path, id: &str) -> Result<Builder, String> {
    let error = |error: rusqlite::Error| format!("Could not read the Devin session: {error}");
    let connection = open(db).map_err(error)?;
    let leaf: Option<i64> = connection
        .query_row(
            "SELECT main_chain_id FROM sessions WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .map_err(error)?;
    let mut statement = connection
        .prepare(
            "SELECT node_id, parent_node_id, chat_message FROM message_nodes WHERE session_id = ?1",
        )
        .map_err(error)?;
    let nodes: HashMap<i64, (Option<i64>, String)> = statement
        .query_map(params![id], |row| {
            Ok((row.get::<_, i64>(0)?, (row.get(1)?, row.get(2)?)))
        })
        .map_err(error)?
        .flatten()
        .collect();
    let mut chain = Vec::new();
    let mut cursor = leaf.or_else(|| nodes.keys().max().copied());
    while let Some(node) = cursor.and_then(|id| nodes.get(&id)) {
        if chain.len() > nodes.len() {
            break;
        }
        chain.push(&node.1);
        cursor = node.0;
    }
    let mut builder = Builder::default();
    for message in chain.into_iter().rev() {
        let Ok(message) = serde_json::from_str::<Value>(message) else {
            continue;
        };
        let content = message["content"].as_str().unwrap_or_default();
        match message["role"].as_str() {
            Some("user") => builder.user(content),
            Some("assistant") => {
                builder.assistant(content);
                for call in message["tool_calls"].as_array().into_iter().flatten() {
                    builder.tool(
                        call["id"].as_str().unwrap_or_default(),
                        call["name"].as_str().unwrap_or("tool"),
                        &call["arguments"],
                    );
                }
            }
            Some("tool") => builder.output(
                message["tool_call_id"].as_str().unwrap_or_default(),
                content,
            ),
            _ => {}
        }
    }
    Ok(builder)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_core::AgentEvent;

    #[test]
    fn follows_the_main_chain_of_a_devin_session() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sessions.db");
        let connection = Connection::open(&db).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, working_directory TEXT NOT NULL, \
                 title TEXT, last_activity_at INTEGER NOT NULL, main_chain_id INTEGER, hidden INTEGER NOT NULL DEFAULT 0);
                 CREATE TABLE message_nodes (session_id TEXT, node_id INTEGER, parent_node_id INTEGER, chat_message TEXT);
                 INSERT INTO sessions VALUES ('quiet-fox', 'C:\\code', 'Plan the UI', 1800000000, 3, 0);
                 INSERT INTO message_nodes VALUES ('quiet-fox', 0, NULL, '{\"role\":\"system\",\"content\":\"rules\"}');
                 INSERT INTO message_nodes VALUES ('quiet-fox', 1, 0, '{\"role\":\"user\",\"content\":\"plan it\"}');
                 INSERT INTO message_nodes VALUES ('quiet-fox', 2, 1, '{\"role\":\"assistant\",\"content\":\"abandoned\"}');
                 INSERT INTO message_nodes VALUES ('quiet-fox', 3, 1, '{\"role\":\"assistant\",\"content\":\"Here is the plan.\"}');",
            )
            .unwrap();
        drop(connection);
        let found = scan(
            &AccountRef::from_slot(hl_core::AccountSlot::DevinMain),
            &db,
            10,
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].title, "Plan the UI");
        let events = load(&db, "quiet-fox").unwrap().finish();
        assert_eq!(
            events,
            vec![
                AgentEvent::UserMessage("plan it".into()),
                AgentEvent::TextDelta("Here is the plan.".into()),
                AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
            ]
        );
    }
}

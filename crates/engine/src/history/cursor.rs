use super::{AccountRef, Builder, FileFingerprint, Found, Source, title_from};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_META_BYTES: u64 = 1024 * 1024;
const MAX_BLOBS: usize = 4096;
const MAX_DEPTH: usize = 16;

fn open(db: &Path) -> rusqlite::Result<Connection> {
    let connection = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(Duration::from_secs(2))?;
    #[cfg(test)]
    OPENED.with(|opened| opened.set(opened.get() + 1));
    Ok(connection)
}

#[cfg(test)]
thread_local! {
    static OPENED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SidecarMeta {
    schema_version: Option<u32>,
    cwd: Option<String>,
    title: Option<String>,
}

fn read_sidecar(path: &Path) -> Option<SidecarMeta> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() || meta.len() > MAX_META_BYTES {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    let parsed: SidecarMeta = serde_json::from_str(&text).ok()?;
    if parsed.schema_version.is_some_and(|version| version != 1) {
        return None;
    }
    Some(parsed)
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    let bytes = text.trim().as_bytes();
    let (pairs, remainder) = bytes.as_chunks::<2>();
    if pairs.is_empty() || !remainder.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(pairs.len());
    for &[hi, lo] in pairs {
        let hi = hex_nibble(hi)?;
        let lo = hex_nibble(lo)?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}

fn read_store_meta(connection: &Connection) -> Option<Value> {
    let raw: String = connection
        .query_row("SELECT value FROM meta WHERE key = '0'", [], |row| {
            row.get(0)
        })
        .ok()?;
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        serde_json::from_str(trimmed).ok()
    } else {
        let decoded = decode_hex(trimmed)?;
        serde_json::from_slice(&decoded).ok()
    }
}

fn store_meta(db: &Path) -> Option<Value> {
    read_store_meta(&open(db).ok()?)
}

fn timestamp_from_meta(meta: &Value) -> Option<DateTime<Utc>> {
    let raw = meta.get("createdAt")?.as_i64()?;
    if raw <= 0 {
        return None;
    }
    if raw > 10_000_000_000 {
        DateTime::from_timestamp_millis(raw)
    } else {
        DateTime::from_timestamp(raw, 0)
    }
}

pub(super) fn scan(account: &AccountRef, root: &Path, limit: usize) -> Vec<Found> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if id.is_empty() {
            continue;
        }
        let db = dir.join("store.db");
        let meta_path = dir.join("meta.json");
        if !db.is_file() {
            continue;
        }
        let Some(sidecar) = read_sidecar(&meta_path) else {
            continue;
        };
        let Some(cwd) = sidecar
            .cwd
            .as_deref()
            .map(str::trim)
            .filter(|cwd| !cwd.is_empty())
        else {
            continue;
        };
        let updated_at = FileFingerprint::at(&db)
            .or_else(|| FileFingerprint::at(&meta_path))
            .map(FileFingerprint::time)
            .or_else(|| timestamp_from_meta(&store_meta(&db)?))
            .unwrap_or_else(|| DateTime::<Utc>::from(std::time::UNIX_EPOCH));
        found.push(Found {
            account: account.clone(),
            native_id: id.clone(),
            title: sidecar
                .title
                .as_deref()
                .and_then(title_from)
                .unwrap_or_default(),
            cwd: PathBuf::from(cwd),
            updated_at,
            source: Source::Cursor { db, id },
        });
    }
    found.sort_by_key(|item| std::cmp::Reverse(item.updated_at));
    found.truncate(limit);
    // Opening a database costs more than all the rest, so only sessions that need a title do it.
    for item in &mut found {
        if item.title.is_empty()
            && let Source::Cursor { db, .. } = &item.source
        {
            item.title = store_meta(db)
                .and_then(|meta| title_from(meta.get("name")?.as_str()?))
                .unwrap_or_else(|| "Cursor session".into());
        }
    }
    found
}

fn read_varint(bytes: &[u8], pos: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    let mut shift = 0u32;
    while *pos < bytes.len() && shift < 64 {
        let byte = bytes[*pos];
        *pos += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
    }
    None
}

fn parse_protobuf_children(bytes: &[u8]) -> Vec<&[u8]> {
    let mut pos = 0usize;
    let mut children = Vec::new();
    while pos < bytes.len() {
        let Some(tag) = read_varint(bytes, &mut pos) else {
            break;
        };
        let field = tag >> 3;
        let wire = tag & 0x7;
        match wire {
            0 => {
                if read_varint(bytes, &mut pos).is_none() {
                    break;
                }
            }
            1 => {
                if pos + 8 > bytes.len() {
                    break;
                }
                pos += 8;
            }
            2 => {
                let Some(len) =
                    read_varint(bytes, &mut pos).and_then(|len| usize::try_from(len).ok())
                else {
                    break;
                };
                if pos.checked_add(len).is_none_or(|end| end > bytes.len()) {
                    break;
                }
                let slice = &bytes[pos..pos + len];
                pos += len;
                if field == 1 {
                    children.push(slice);
                }
            }
            5 => {
                if pos + 4 > bytes.len() {
                    break;
                }
                pos += 4;
            }
            _ => break,
        }
    }
    children
}

fn strip_user_info_preamble(text: &str) -> &str {
    let trimmed = text.trim_start();
    if let Some(rest) = trimmed.strip_prefix("<user_info>")
        && let Some(end) = rest.find("</user_info>")
    {
        return rest[end + "</user_info>".len()..].trim_start();
    }
    trimmed
}

fn extract_text_parts(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => {
            let mut out = String::new();
            for part in parts {
                if let Some(text) = part.as_str().or_else(|| {
                    (part["type"].as_str() == Some("text") || part["type"].is_null())
                        .then(|| part["text"].as_str())
                        .flatten()
                }) {
                    if !out.is_empty() && !text.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(text);
                }
            }
            out
        }
        _ => String::new(),
    }
}

fn format_tool_result(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn ingest_message(message: &Value, builder: &mut Builder) {
    match message["role"].as_str() {
        Some("user") => {
            let text = extract_text_parts(&message["content"]);
            let text = strip_user_info_preamble(&text);
            builder.user(text);
        }
        Some("assistant") => match &message["content"] {
            Value::String(text) => builder.assistant(text),
            Value::Array(parts) => {
                for part in parts {
                    match part["type"].as_str() {
                        Some("text") => {
                            if let Some(text) = part["text"].as_str() {
                                builder.assistant(text);
                            }
                        }
                        Some("reasoning" | "thinking") => {
                            if let Some(text) = part["text"]
                                .as_str()
                                .or_else(|| part["reasoning"].as_str())
                                .or_else(|| part["thinking"].as_str())
                            {
                                builder.thought(text);
                            }
                        }
                        Some("tool-call" | "tool_use") => {
                            let id = part["toolCallId"]
                                .as_str()
                                .or_else(|| part["id"].as_str())
                                .unwrap_or_default();
                            let name = part["toolName"]
                                .as_str()
                                .or_else(|| part["name"].as_str())
                                .unwrap_or("tool");
                            let args = part
                                .get("args")
                                .or_else(|| part.get("input"))
                                .unwrap_or(&Value::Null);
                            builder.tool(id, name, args);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        },
        Some("tool") => {
            if let Some(parts) = message["content"].as_array() {
                for part in parts {
                    if part["type"].as_str() == Some("tool-result") {
                        let id = part["toolCallId"]
                            .as_str()
                            .or_else(|| part["id"].as_str())
                            .unwrap_or_default();
                        let output = format_tool_result(
                            part.get("result")
                                .or_else(|| part.get("output"))
                                .unwrap_or(&Value::Null),
                        );
                        builder.output(id, &output);
                    }
                }
            } else if let Some(text) = message["content"].as_str() {
                builder.output(message["toolCallId"].as_str().unwrap_or_default(), text);
            }
        }
        _ => {}
    }
}

fn walk_blob(
    connection: &Connection,
    blob_id: &str,
    depth: usize,
    visited: &mut HashSet<String>,
    builder: &mut Builder,
) {
    if depth > MAX_DEPTH || visited.len() >= MAX_BLOBS || !visited.insert(blob_id.to_owned()) {
        return;
    }
    let Ok(data) = connection
        .prepare_cached("SELECT data FROM blobs WHERE id = ?1")
        .and_then(|mut statement| {
            statement.query_row(params![blob_id], |row| row.get::<_, Vec<u8>>(0))
        })
    else {
        return;
    };
    let trimmed = data
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .map_or(&data[..], |start| &data[start..]);
    if trimmed.starts_with(b"{")
        && let Ok(message) = serde_json::from_slice::<Value>(trimmed)
    {
        ingest_message(&message, builder);
        return;
    }
    for child in parse_protobuf_children(&data) {
        if child.len() == 32 {
            let child_id = encode_hex(child);
            walk_blob(connection, &child_id, depth + 1, visited, builder);
        } else if child.starts_with(b"{")
            && let Ok(message) = serde_json::from_slice::<Value>(child)
        {
            ingest_message(&message, builder);
        }
    }
}

pub(super) fn load(db: &Path, _id: &str) -> Result<Builder, String> {
    let error = |error: rusqlite::Error| format!("Could not read the Cursor session: {error}");
    let connection = open(db).map_err(error)?;
    let mut builder = Builder::default();
    let Some(meta) = read_store_meta(&connection) else {
        return Ok(builder);
    };
    let Some(root_id) = meta
        .get("latestRootBlobId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    else {
        return Ok(builder);
    };
    let mut visited = HashSet::new();
    walk_blob(&connection, root_id, 0, &mut visited, &mut builder);
    Ok(builder)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_core::{AgentEvent, StopReason, ToolContent};
    use sha2::{Digest, Sha256};

    fn pb_field1_bytes(payload: &[u8]) -> Vec<u8> {
        let mut out = vec![(1 << 3) | 2];
        let mut len = payload.len();
        loop {
            let mut byte = (len & 0x7f) as u8;
            len >>= 7;
            if len != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if len == 0 {
                break;
            }
        }
        out.extend_from_slice(payload);
        out
    }

    fn insert_blob(conn: &Connection, data: &[u8]) -> [u8; 32] {
        let digest: [u8; 32] = Sha256::digest(data).into();
        let id = encode_hex(&digest);
        conn.execute(
            "INSERT INTO blobs (id, data) VALUES (?1, ?2)",
            params![id, data],
        )
        .unwrap();
        digest
    }

    #[test]
    fn a_scan_opens_only_the_databases_of_listed_sessions_without_a_title() {
        let dir = tempfile::tempdir().unwrap();
        let start = std::time::SystemTime::now() - Duration::from_secs(1000);
        // The oldest one has no title either, but it is not listed.
        for (index, title) in ["", "Second", "", "Fourth"].iter().enumerate() {
            let session = dir.path().join(format!("s{index}"));
            std::fs::create_dir_all(&session).unwrap();
            std::fs::write(
                session.join("meta.json"),
                format!(r#"{{"schemaVersion":1,"cwd":"/code","title":"{title}"}}"#),
            )
            .unwrap();
            let db = session.join("store.db");
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch("CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);")
                .unwrap();
            conn.execute(
                "INSERT INTO meta (key, value) VALUES ('0', ?1)",
                params![format!(r#"{{"name":"Stored {index}"}}"#)],
            )
            .unwrap();
            drop(conn);
            let file = std::fs::File::options().write(true).open(&db).unwrap();
            file.set_modified(start + Duration::from_secs(index as u64))
                .unwrap();
        }
        OPENED.with(|opened| opened.set(0));
        let account = AccountRef::from_slot(hl_core::AccountSlot::CursorMain);
        let found = scan(&account, dir.path(), 3);
        let titles: Vec<_> = found.iter().map(|item| item.title.as_str()).collect();
        assert_eq!(titles, ["Fourth", "Stored 2", "Second"]);
        assert_eq!(OPENED.with(std::cell::Cell::get), 1);
    }

    #[test]
    fn scans_and_loads_cursor_acp_sessions_with_protobuf_root_and_vercel_messages() {
        let dir = tempfile::tempdir().unwrap();
        let session_dir = dir.path().join("sess-cursor-1");
        std::fs::create_dir_all(&session_dir).unwrap();
        std::fs::write(
            session_dir.join("meta.json"),
            r#"{"schemaVersion":1,"cwd":"/workspace/app","title":"Fix auth flow"}"#,
        )
        .unwrap();
        let db = session_dir.join("store.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE blobs (id TEXT PRIMARY KEY, data BLOB);
             CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);",
        )
        .unwrap();

        let user = insert_blob(
            &conn,
            br#"{"role":"user","content":"<user_info>os: linux</user_info>\nFix the login bug"}"#,
        );
        let assistant = insert_blob(
            &conn,
            br#"{"role":"assistant","content":[{"type":"reasoning","text":"Checking login.rs"},{"type":"tool-call","toolCallId":"call-1","toolName":"Read","args":{"path":"src/login.rs"}},{"type":"text","text":"I fixed the token check."}]}"#,
        );
        let tool = insert_blob(
            &conn,
            br#"{"role":"tool","content":[{"type":"tool-result","toolCallId":"call-1","toolName":"Read","result":"fn login() {}"}]}"#,
        );
        let mut root_bytes = Vec::new();
        for child in [user, assistant, tool] {
            root_bytes.extend_from_slice(&pb_field1_bytes(&child));
        }
        let root_digest = insert_blob(&conn, &root_bytes);
        let meta_json = serde_json::json!({
            "agentId": "sess-cursor-1",
            "name": "Fallback title",
            "createdAt": 1_800_000_000_000i64,
            "latestRootBlobId": encode_hex(&root_digest)
        })
        .to_string();
        let meta_hex = encode_hex(meta_json.as_bytes());
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('0', ?1)",
            params![meta_hex],
        )
        .unwrap();
        drop(conn);

        let found = scan(
            &AccountRef::from_slot(hl_core::AccountSlot::CursorMain),
            dir.path(),
            10,
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].native_id, "sess-cursor-1");
        assert_eq!(found[0].title, "Fix auth flow");
        assert_eq!(found[0].cwd, PathBuf::from("/workspace/app"));

        let events = load(&db, "sess-cursor-1").unwrap().finish();
        assert_eq!(
            events[0],
            AgentEvent::UserMessage("Fix the login bug".into())
        );
        assert_eq!(
            events[1],
            AgentEvent::ThoughtDelta("Checking login.rs".into())
        );
        assert!(matches!(&events[2], AgentEvent::ToolCall(call) if call.id.0 == "call-1"));
        assert_eq!(
            events[3],
            AgentEvent::TextDelta("I fixed the token check.".into())
        );
        assert!(matches!(
            &events[4],
            AgentEvent::ToolUpdate(update)
                if update.id.0 == "call-1"
                    && update.content == Some(vec![ToolContent::Text("fn login() {}".into())])
        ));
        assert_eq!(events[5], AgentEvent::TurnEnded(StopReason::EndTurn));
    }
}

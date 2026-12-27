#![allow(unused_imports)]
use hl_core::{
    ContextEntry, ContextEntrySummary, ContextScope, ContextUpdate, ContextUpdateKind,
    HandoffRecord, OwnershipRecord, RunBrief, SharedContext, SharedText, VerificationStatus,
    WorkerId, WorkerLabel,
};
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter,
};
use serde_json::json;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub type Result<T> = std::result::Result<T, ContextError>;

#[derive(Debug)]
pub enum ContextError {
    Io(std::io::Error),
    Sqlite(rusqlite::Error),
    Json(serde_json::Error),
    Type(rusqlite::types::FromSqlError),
    InvalidInput(String),
}

impl fmt::Display for ContextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "context store I/O failed: {error}"),
            Self::Sqlite(error) => write!(f, "context store database failed: {error}"),
            Self::Json(error) => write!(f, "context store encoding failed: {error}"),
            Self::Type(error) => write!(f, "context store type decoding failed: {error}"),
            Self::InvalidInput(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ContextError {}

impl From<std::io::Error> for ContextError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<rusqlite::Error> for ContextError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<serde_json::Error> for ContextError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

impl From<rusqlite::types::FromSqlError> for ContextError {
    fn from(error: rusqlite::types::FromSqlError) -> Self {
        Self::Type(error)
    }
}

pub(super) const PREAMBLE_HANDOFF_LIMIT: usize = 3;
pub(super) const PREAMBLE_PROJECTION_PREVIEW_BYTES: usize = 4096;

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct HandoffPreview {
    pub worker: WorkerId,
    pub label: WorkerLabel,
    pub verification_status: VerificationStatus,
    pub summary_preview: String,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

pub(super) fn deterministic_worker_id(label: &WorkerLabel) -> WorkerId {
    WorkerId(uuid::Uuid::new_v5(
        &uuid::Uuid::NAMESPACE_URL,
        format!("hyperlattice-worker:{label}").as_bytes(),
    ))
}

pub(super) fn shared_text(value: &str) -> SharedText {
    Arc::from(value)
}

pub(super) fn shared_texts(values: &[String]) -> Vec<SharedText> {
    values.iter().map(|value| shared_text(value)).collect()
}

pub(super) fn parse_worker_id(value: String) -> Result<WorkerId> {
    value
        .parse()
        .map_err(|error| invalid(format!("invalid worker id in context store: {error}")))
}

pub(super) fn parse_optional_worker_id(value: Option<String>) -> Result<Option<WorkerId>> {
    value.map(parse_worker_id).transpose()
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ContextStats {
    pub entries: u64,
    pub handoffs: u64,
    pub ownership: u64,
    pub latest_sequence: u64,
    pub has_brief: bool,
}

struct EntryPageSelection<'a> {
    keys: &'a [String],
    prefixes: &'a [String],
    after: Option<&'a str>,
    limit: usize,
}

struct ConsistentRead<'conn> {
    connection: &'conn Connection,
}

impl<'conn> ConsistentRead<'conn> {
    fn begin(connection: &'conn Connection) -> Result<Self> {
        connection.execute_batch("BEGIN DEFERRED")?;
        Ok(Self { connection })
    }
}

impl Drop for ConsistentRead<'_> {
    fn drop(&mut self) {
        let _ = self.connection.execute_batch("ROLLBACK");
    }
}

pub struct ContextStore {
    connection: Connection,
}

mod migrate;
mod preamble;
mod read;
mod write;

#[allow(unused_imports)]
use migrate::{table_exists, table_has_column};

struct PreambleBrief {
    goal: String,
    constraints: String,
    verification_commands: String,
}

pub(super) fn sanitize_preamble_text(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character == '\u{2028}' || character == '\u{2029}' {
                ' '
            } else if character.is_control() {
                '\u{fffd}'
            } else {
                character
            }
        })
        .collect()
}

pub(super) fn byte_preview(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

pub(super) fn command_lines_preview(commands: &[String], max_bytes: usize) -> String {
    let mut rendered = String::new();
    for command in commands {
        rendered.push_str("- ");
        rendered.push_str(&sanitize_preamble_text(command));
        rendered.push('\n');
        if rendered.len() >= max_bytes {
            break;
        }
    }
    byte_preview(&rendered, max_bytes)
}

pub(super) fn joined_preview<S: AsRef<str>>(values: &[S], max_bytes: usize) -> String {
    let mut rendered = String::new();
    for (index, value) in values.iter().enumerate() {
        if index != 0 {
            rendered.push_str(", ");
        }
        rendered.push_str(&sanitize_preamble_text(value.as_ref()));
        if rendered.len() >= max_bytes {
            break;
        }
    }
    byte_preview(&rendered, max_bytes)
}

pub(super) fn migration_applied(connection: &Connection, name: &str) -> Result<bool> {
    Ok(connection
        .prepare_cached("SELECT 1 FROM context_migrations WHERE name = ?1")?
        .query_row(params![name], |_| Ok(()))
        .optional()?
        .is_some())
}

pub(super) fn projection_column_exists(
    transaction: &Transaction<'_>,
    table: &str,
    column: &str,
) -> Result<bool> {
    let mut statement = transaction.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        if row.get::<_, String>(1)? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn ensure_projection_previews(connection: &mut Connection) -> Result<()> {
    const MIGRATION: &str = "preamble_projection_previews_v2";
    if migration_applied(connection, MIGRATION)? {
        return Ok(());
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for (table, column, definition) in [
        ("briefs", "goal_preview", "TEXT NOT NULL DEFAULT ''"),
        (
            "briefs",
            "constraints_preview_json",
            "TEXT NOT NULL DEFAULT ''",
        ),
        (
            "briefs",
            "verification_preview_json",
            "TEXT NOT NULL DEFAULT ''",
        ),
        (
            "ownership",
            "owned_globs_preview_json",
            "TEXT NOT NULL DEFAULT ''",
        ),
    ] {
        if !projection_column_exists(&transaction, table, column)? {
            transaction.execute_batch(&format!(
                "ALTER TABLE {table} ADD COLUMN {column} {definition}"
            ))?;
        }
    }

    let briefs = {
        let mut statement = transaction
            .prepare("SELECT scope, goal, constraints_json, verification_json FROM briefs")?;
        let mut rows = statement.query([])?;
        let mut rows_out = Vec::new();
        while let Some(row) = rows.next()? {
            let constraints: Vec<String> = serde_json::from_str(&row.get::<_, String>(2)?)?;
            let verification: Vec<String> = serde_json::from_str(&row.get::<_, String>(3)?)?;
            rows_out.push((
                row.get::<_, String>(0)?,
                byte_preview(
                    &sanitize_preamble_text(&row.get::<_, String>(1)?),
                    PREAMBLE_PROJECTION_PREVIEW_BYTES,
                ),
                command_lines_preview(&constraints, PREAMBLE_PROJECTION_PREVIEW_BYTES),
                command_lines_preview(&verification, PREAMBLE_PROJECTION_PREVIEW_BYTES),
            ));
        }
        rows_out
    };
    {
        let mut update = transaction.prepare(
            "UPDATE briefs
             SET goal_preview = ?2,
                 constraints_preview_json = ?3,
                 verification_preview_json = ?4
             WHERE scope = ?1",
        )?;
        for (scope, goal, constraints, verification) in briefs {
            update.execute(params![scope, goal, constraints, verification])?;
        }
    }

    let ownership_rows = {
        let mut statement =
            transaction.prepare("SELECT scope, worker, owned_globs_json FROM ownership")?;
        let mut rows = statement.query([])?;
        let mut rows_out = Vec::new();
        while let Some(row) = rows.next()? {
            let globs: Vec<String> = serde_json::from_str(&row.get::<_, String>(2)?)?;
            rows_out.push((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                joined_preview(&globs, PREAMBLE_PROJECTION_PREVIEW_BYTES),
            ));
        }
        rows_out
    };
    {
        let mut update = transaction.prepare(
            "UPDATE ownership SET owned_globs_preview_json = ?3
             WHERE scope = ?1 AND worker = ?2",
        )?;
        for (scope, worker, preview) in ownership_rows {
            update.execute(params![scope, worker, preview])?;
        }
    }
    transaction.execute(
        "INSERT OR IGNORE INTO context_migrations(name, applied_at) VALUES (?1, ?2)",
        params![MIGRATION, now_ms()],
    )?;
    transaction.commit()?;
    Ok(())
}

pub(super) fn replace_latest_event_projection(transaction: &Transaction<'_>) -> Result<()> {
    transaction.execute("DELETE FROM context_latest_events", [])?;
    transaction.execute(
        "INSERT OR REPLACE INTO context_latest_events(scope, kind, subject_key, subject_worker, id)
         SELECT scope, kind,
                CASE WHEN kind = 'entry' THEN COALESCE(key, '') ELSE '' END,
                CASE WHEN kind IN ('handoff', 'ownership') THEN COALESCE(worker, '') ELSE '' END,
                MAX(id)
         FROM context_events
         GROUP BY scope, kind,
                  CASE WHEN kind = 'entry' THEN COALESCE(key, '') ELSE '' END,
                  CASE WHEN kind IN ('handoff', 'ownership') THEN COALESCE(worker, '') ELSE '' END",
        [],
    )?;
    transaction.execute(
        "INSERT OR REPLACE INTO context_migrations(name, applied_at) VALUES ('latest-events-v1', ?1)",
        params![now_ms()],
    )?;
    Ok(())
}

pub(super) fn ensure_canonical_event_workers(connection: &mut Connection) -> Result<()> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let applied: Option<i64> = transaction
        .query_row(
            "SELECT applied_at FROM context_migrations WHERE name = 'canonical-event-workers-v1'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if applied.is_some() {
        transaction.commit()?;
        return Ok(());
    }
    let mut after_id = i64::MIN;
    loop {
        let events: Vec<(i64, String)> = {
            let mut statement = transaction.prepare(
                "SELECT id, worker FROM context_events
                 WHERE worker IS NOT NULL AND id > ?1
                 ORDER BY id
                 LIMIT 8192",
            )?;
            let rows = statement.query_map(params![after_id], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        let Some((last_id, _)) = events.last() else {
            break;
        };
        after_id = *last_id;
        for (id, worker) in events {
            let Ok(parsed) = worker.parse::<uuid::Uuid>() else {
                continue;
            };
            let canonical = parsed.to_string();
            if canonical != worker {
                transaction.execute(
                    "UPDATE context_events SET worker = ?2 WHERE id = ?1",
                    params![id, canonical],
                )?;
            }
        }
    }
    replace_latest_event_projection(&transaction)?;
    transaction.execute(
        "INSERT INTO context_migrations(name, applied_at) VALUES ('canonical-event-workers-v1', ?1)",
        params![now_ms()],
    )?;
    transaction.commit()?;
    Ok(())
}

pub(super) fn ensure_latest_event_projection(connection: &mut Connection) -> Result<()> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let applied: Option<i64> = transaction
        .query_row(
            "SELECT applied_at FROM context_migrations WHERE name = 'latest-events-v1'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if applied.is_some() {
        transaction.commit()?;
        return Ok(());
    }
    replace_latest_event_projection(&transaction)?;
    transaction.commit()?;
    Ok(())
}

pub(super) fn ensure_private_file(path: &Path) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

pub(super) fn is_lock_contention(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked,
                ..
            },
            _
        )
    )
}

pub(super) fn invalid(message: impl Into<String>) -> ContextError {
    ContextError::InvalidInput(message.into())
}

pub(super) fn validate_worker_update_kind(kind: ContextUpdateKind) -> Result<()> {
    if matches!(
        kind,
        ContextUpdateKind::Handoff | ContextUpdateKind::Ownership
    ) {
        Ok(())
    } else {
        Err(invalid(
            "worker-filtered updates require the handoff or ownership kind",
        ))
    }
}

pub(super) fn validate_key(key: &str) -> Result<()> {
    if key.trim().is_empty() {
        return Err(invalid("context key cannot be empty"));
    }
    if key.chars().any(char::is_control) {
        return Err(invalid("context key cannot contain control characters"));
    }
    Ok(())
}

pub(super) fn validate_key_prefix(prefix: &str) -> Result<()> {
    if prefix.chars().any(char::is_control) {
        return Err(invalid(
            "context key prefix cannot contain control characters",
        ));
    }
    Ok(())
}

pub(super) fn prepare_event_inserter<'tx>(
    transaction: &'tx Transaction<'_>,
) -> Result<(
    rusqlite::CachedStatement<'tx>,
    rusqlite::CachedStatement<'tx>,
)> {
    Ok((
        transaction.prepare_cached(
            "INSERT INTO context_events(scope, kind, key, worker, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             RETURNING id",
        )?,
        transaction.prepare_cached(
            "INSERT INTO context_latest_events(scope, kind, subject_key, subject_worker, id)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(scope, kind, subject_key, subject_worker) DO UPDATE SET
                id = excluded.id
             WHERE excluded.id > context_latest_events.id",
        )?,
    ))
}

pub(super) fn insert_prepared_event(
    insert: &mut rusqlite::CachedStatement<'_>,
    latest: &mut rusqlite::CachedStatement<'_>,
    scope: &str,
    kind: ContextUpdateKind,
    key: Option<&str>,
    worker: Option<&str>,
    updated_at: i64,
) -> Result<()> {
    let kind_name = update_kind_name(kind);
    let (subject_key, subject_worker) = match kind {
        ContextUpdateKind::Entry => (key.unwrap_or(""), ""),
        ContextUpdateKind::Handoff | ContextUpdateKind::Ownership => ("", worker.unwrap_or("")),
        ContextUpdateKind::RunCreated | ContextUpdateKind::Brief => ("", ""),
    };
    let id = insert.query_row(params![scope, kind_name, key, worker, updated_at], |row| {
        row.get::<_, i64>(0)
    })?;
    latest.execute(params![scope, kind_name, subject_key, subject_worker, id])?;
    Ok(())
}

pub(super) fn insert_event(
    transaction: &Transaction<'_>,
    scope: &str,
    kind: ContextUpdateKind,
    key: Option<&str>,
    worker: Option<&str>,
    updated_at: i64,
) -> Result<()> {
    let (mut insert, mut latest) = prepare_event_inserter(transaction)?;
    insert_prepared_event(
        &mut insert,
        &mut latest,
        scope,
        kind,
        key,
        worker,
        updated_at,
    )
}

pub(super) fn update_prefix_successor(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        if last < '\u{10ffff}' {
            let mut next = last as u32 + 1;
            while (0xd800..=0xdfff).contains(&next) {
                next += 1;
            }
            chars.push(char::from_u32(next)?);
            return Some(chars.into_iter().collect());
        }
    }
    None
}

type ContextUpdateRow = (i64, String, Option<String>, Option<String>, i64);

pub(super) fn update_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ContextUpdateRow> {
    Ok((
        row.get::<_, i64>(0)?,
        row.get::<_, String>(1)?,
        row.get::<_, Option<String>>(2)?,
        row.get::<_, Option<String>>(3)?,
        row.get::<_, i64>(4)?,
    ))
}

pub(super) fn decode_update(scope: ContextScope, row: ContextUpdateRow) -> Result<ContextUpdate> {
    let (sequence, kind, key, worker, updated_at) = row;
    Ok(ContextUpdate {
        sequence: sequence as u64,
        scope,
        kind: parse_update_kind(&kind)?,
        subject: key.map(|key| shared_text(&key)),
        worker: parse_optional_worker_id(worker)?,
        updated_at: time(updated_at),
    })
}

pub(super) fn prefix_successor(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        if last < '\u{10ffff}' {
            let mut next = last as u32 + 1;
            while (0xd800..=0xdfff).contains(&next) {
                next += 1;
            }
            chars.push(char::from_u32(next)?);
            return Some(chars.into_iter().collect());
        }
    }
    None
}

pub(super) fn entry_summary_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ContextEntrySummary> {
    let key: String = row.get(0)?;
    let author_worker = row
        .get::<_, Option<String>>(1)?
        .map(|worker| {
            worker
                .parse()
                .map_err(|error: uuid::Error| rusqlite::types::FromSqlError::Other(error.into()))
        })
        .transpose()?;
    Ok(ContextEntrySummary {
        key: shared_text(&key),
        author_worker,
        version: row.get::<_, i64>(2)? as u64,
        updated_at: time(row.get(3)?),
    })
}

pub(super) fn entry_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ContextEntry> {
    let key: String = row.get(0)?;
    let value: String = row.get(1)?;
    let author_worker = row
        .get::<_, Option<String>>(2)?
        .map(|worker| {
            worker
                .parse()
                .map_err(|error: uuid::Error| rusqlite::types::FromSqlError::Other(error.into()))
        })
        .transpose()?;
    Ok(ContextEntry {
        key: shared_text(&key),
        value: shared_text(&value),
        author_worker,
        version: row.get::<_, i64>(3)? as u64,
        updated_at: time(row.get(4)?),
    })
}

pub(super) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub(super) fn time(ms: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default()
}

pub(super) fn inline_text(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .map(|character| {
            if character.is_control() {
                '\u{fffd}'
            } else {
                character
            }
        })
        .collect()
}

pub(super) fn handoff_preview(summary: &str) -> String {
    inline_text(&summary.chars().take(160).collect::<String>())
}

struct BoundedOutput {
    output: String,
    max_bytes: usize,
    truncated: bool,
}

impl BoundedOutput {
    fn new(max_bytes: usize) -> Self {
        Self {
            output: String::with_capacity(max_bytes.min(4096)),
            max_bytes,
            truncated: max_bytes == 0,
        }
    }

    fn is_open(&self) -> bool {
        !self.truncated && self.output.len() < self.max_bytes
    }

    fn push(&mut self, text: &str) {
        if !self.is_open() {
            return;
        }
        let remaining = self.max_bytes - self.output.len();
        if text.len() <= remaining {
            self.output.push_str(text);
        } else {
            let mut end = remaining;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            self.output.push_str(&text[..end]);
            self.truncated = true;
        }
    }

    fn finish(self) -> String {
        self.output
    }
}

pub(super) fn status_name(status: VerificationStatus) -> &'static str {
    match status {
        VerificationStatus::Unknown => "unknown",
        VerificationStatus::Ok => "ok",
        VerificationStatus::Blocked => "blocked",
        VerificationStatus::Failed => "failed",
    }
}

pub(super) fn parse_status(status: &str) -> Result<VerificationStatus> {
    match status {
        "unknown" => Ok(VerificationStatus::Unknown),
        "ok" => Ok(VerificationStatus::Ok),
        "blocked" => Ok(VerificationStatus::Blocked),
        "failed" => Ok(VerificationStatus::Failed),
        _ => Err(invalid("unknown verification status in context store")),
    }
}

pub(super) fn update_kind_name(kind: ContextUpdateKind) -> &'static str {
    kind.slug()
}

pub(super) fn parse_update_kind(kind: &str) -> Result<ContextUpdateKind> {
    kind.parse()
        .map_err(|_| invalid("unknown update kind in context store"))
}

pub fn update_json(update: &ContextUpdate) -> serde_json::Value {
    json!({
        "type": "context_updated",
        "sequence": update.sequence,
        "scope": update.scope.to_string(),
        "kind": update.kind,
        "subject": update.subject,
        "worker": update.worker,
        "updated_at": update.updated_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_core::{OrchestrationRunId, ProjectId};

    fn scope() -> ContextScope {
        ContextScope::Run(OrchestrationRunId::from_u128(42))
    }

    fn store() -> (tempfile::TempDir, ContextStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = ContextStore::open(dir.path()).unwrap();
        (dir, store)
    }

    fn labeled_worker(label: &'static str) -> (WorkerId, WorkerLabel) {
        let label = WorkerLabel::new(label);
        (deterministic_worker_id(&label), label)
    }

    #[cfg(unix)]
    #[test]
    fn database_is_private_to_the_owner() {
        use std::os::unix::fs::PermissionsExt;

        let (dir, _store) = store();
        let permissions = std::fs::metadata(dir.path().join("context.sqlite3"))
            .unwrap()
            .permissions();
        assert_eq!(permissions.mode() & 0o777, 0o600);
    }

    #[test]
    fn entry_summary_pages_filter_prefixes_and_resume_after_cursors() {
        let (_dir, mut store) = store();
        for key in ["alpha-1", "alpha-2", "beta-1", "zeta"] {
            store.set_entry(scope(), key, "value", None).unwrap();
        }
        let first = store
            .entry_summary_page(scope(), Some("alpha"), None, 1)
            .unwrap();
        assert_eq!(first[0].key.as_ref(), "alpha-1");
        let second = store
            .entry_summary_page(scope(), Some("alpha"), Some(&first[0].key), 10)
            .unwrap();
        assert_eq!(second[0].key.as_ref(), "alpha-2");
    }

    #[test]
    fn legacy_entry_worker_labels_are_migrated_for_summaries() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("context.sqlite3");
        {
            let connection = Connection::open(&database).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE entries (
                        scope TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL,
                        author_worker TEXT, version INTEGER NOT NULL, updated_at INTEGER NOT NULL,
                        PRIMARY KEY (scope, key)
                    ) STRICT, WITHOUT ROWID;
                    CREATE TABLE context_events (
                        id INTEGER PRIMARY KEY, scope TEXT NOT NULL, kind TEXT NOT NULL,
                        key TEXT, worker TEXT, updated_at INTEGER NOT NULL
                    ) STRICT;
                    PRAGMA user_version = 1;",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO entries VALUES (?1, 'contract', 'value', 'worker-a', 1, 1)",
                    params![scope().storage_key()],
                )
                .unwrap();
        }
        let store = ContextStore::open_database(&database).unwrap();
        let summaries = store.entry_summaries(scope()).unwrap();
        assert_eq!(
            summaries[0].author_worker,
            Some(deterministic_worker_id(&WorkerLabel::new("worker-a")))
        );
    }

    #[test]
    fn entry_summary_reads_one_metadata_row() {
        let (_dir, mut store) = store();
        let worker = WorkerId::from_u128(42);
        store
            .set_entry(scope(), "contract", "large-value", Some(&worker))
            .unwrap();
        let summary = store.entry_summary(scope(), "contract").unwrap().unwrap();
        assert_eq!(summary.key.as_ref(), "contract");
        assert_eq!(summary.author_worker, Some(worker));
        assert_eq!(summary.version, 1);
        assert!(store.entry_summary(scope(), "missing").unwrap().is_none());
    }

    #[test]
    fn entry_summaries_omit_values() {
        let (_dir, mut store) = store();
        let worker = WorkerId::from_u128(42);
        store
            .set_entry(scope(), "contract", "large-value", Some(&worker))
            .unwrap();
        let summaries = store.entry_summaries(scope()).unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].key.as_ref(), "contract");
        assert_eq!(summaries[0].author_worker, Some(worker));
        assert_eq!(summaries[0].version, 1);
    }

    #[test]
    fn entries_round_trip_and_version() {
        let (_dir, mut store) = store();
        let (_worker_id, worker) = labeled_worker("worker-a");
        let worker = deterministic_worker_id(&worker);
        let first = store
            .set_entry(scope(), "contract", "v1", Some(&worker))
            .unwrap();
        assert_eq!(first.version, 1);
        let second = store
            .set_entry(scope(), "contract", "v2", Some(&worker))
            .unwrap();
        assert_eq!(second.version, 2);
        let loaded = store.entry(scope(), "contract").unwrap().unwrap();
        assert_eq!(loaded.value.as_ref(), "v2");
        assert_eq!(loaded.author_worker, Some(worker));
        assert_eq!(store.entries(scope()).unwrap().len(), 1);
    }

    #[test]
    fn entry_key_counts_combine_exact_keys_and_prefixes_without_duplicates() {
        let (_dir, mut store) = store();
        for key in [
            "alpha-one",
            "alpha-two",
            "beta",
            "manual",
            "manual-extra",
            " plan",
        ] {
            store.set_entry(scope(), key, "value", None).unwrap();
        }
        let keys = vec!["manual".to_owned(), "missing".to_owned()];
        let prefixes = vec!["alpha".to_owned()];
        assert_eq!(
            store
                .count_entry_keys_and_prefixes(scope(), &keys, &prefixes)
                .unwrap(),
            3
        );
        assert_eq!(
            store
                .count_entry_keys_and_prefixes(
                    scope(),
                    &["manual".to_owned()],
                    &["man".to_owned()],
                )
                .unwrap(),
            2
        );
        assert_eq!(
            store
                .count_entry_keys_and_prefixes(scope(), &[], &[" ".to_owned()])
                .unwrap(),
            1
        );
        assert_eq!(
            store
                .count_entry_keys_and_prefixes(scope(), &[], &[String::new()])
                .unwrap(),
            6
        );
        assert_eq!(
            store
                .count_entry_keys_and_prefixes(scope(), &[], &[])
                .unwrap(),
            0
        );
        assert!(
            store
                .count_entry_keys_and_prefixes(scope(), &["bad\nkey".to_owned()], &[])
                .is_err()
        );
    }

    #[test]
    fn entry_summary_pages_merge_exact_keys_and_prefixes_without_duplicates() {
        let (_dir, mut store) = store();
        for key in [
            "alpha-one",
            "alpha-two",
            "beta",
            "manual",
            "manual-extra",
            " plan",
        ] {
            store.set_entry(scope(), key, "value", None).unwrap();
        }
        let keys = vec!["manual".to_owned(), "alpha-one".to_owned()];
        let prefixes = vec!["alpha".to_owned()];

        let entries = store
            .entry_summary_page_keys_and_prefixes(scope(), &keys, &prefixes, None, 10)
            .unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.key.as_ref())
                .collect::<Vec<_>>(),
            vec!["alpha-one", "alpha-two", "manual"]
        );
        let entries = store
            .entry_summary_page_keys_and_prefixes(scope(), &keys, &prefixes, Some("alpha-one"), 10)
            .unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.key.as_ref())
                .collect::<Vec<_>>(),
            vec!["alpha-two", "manual"]
        );

        let overlapping = store
            .entry_summary_page_keys_and_prefixes(
                scope(),
                &["manual".to_owned()],
                &["man".to_owned()],
                None,
                10,
            )
            .unwrap();
        assert_eq!(
            overlapping
                .iter()
                .map(|entry| entry.key.as_ref())
                .collect::<Vec<_>>(),
            vec!["manual", "manual-extra"]
        );
        let whitespace = store
            .entry_summary_page_keys_and_prefixes(scope(), &[], &[" ".to_owned()], None, 10)
            .unwrap();
        assert_eq!(
            whitespace
                .iter()
                .map(|entry| entry.key.as_ref())
                .collect::<Vec<_>>(),
            vec![" plan"]
        );
        assert!(
            store
                .entry_summary_page_keys_and_prefixes(scope(), &[], &[], None, 10)
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .entry_summary_page_keys_and_prefixes(
                    scope(),
                    &["bad\nkey".to_owned()],
                    &[],
                    None,
                    10,
                )
                .is_err()
        );
    }

    #[test]
    fn entry_page_stops_exact_lookups_after_limit_matches_before_merging_prefixes() {
        let (_dir, mut store) = store();
        for key in ["a", "b-one", "d", "e", "f"] {
            store.set_entry(scope(), key, "value", None).unwrap();
        }
        let keys = ["f", "a", "e", "c", "d"].map(str::to_owned);
        let page = store
            .entry_page_keys_and_prefixes_projection(
                scope(),
                EntryPageSelection {
                    keys: &keys,
                    prefixes: &["b-".to_owned()],
                    after: Some("a"),
                    limit: 2,
                },
                "key",
                |row| {
                    let key: String = row.get(0)?;
                    assert_ne!(key, "f", "already found two exact matches");
                    Ok(key)
                },
                String::as_str,
            )
            .unwrap();
        assert_eq!(page, ["b-one", "d"]);
    }

    #[test]
    fn entry_value_pages_merge_exact_keys_and_prefixes_without_duplicates() {
        let (_dir, mut store) = store();
        for key in ["alpha-one", "alpha-two", "beta", "manual", "manual-extra"] {
            store
                .set_entry(scope(), key, &format!("value-{key}"), None)
                .unwrap();
        }
        let keys = vec!["manual".to_owned(), "alpha-one".to_owned()];
        let prefixes = vec!["alpha".to_owned()];

        let entries = store
            .entry_page_keys_and_prefixes(scope(), &keys, &prefixes, None, 10)
            .unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| (entry.key.as_ref(), entry.value.as_ref()))
                .collect::<Vec<_>>(),
            vec![
                ("alpha-one", "value-alpha-one"),
                ("alpha-two", "value-alpha-two"),
                ("manual", "value-manual"),
            ]
        );

        let overlapping = store
            .entry_page_keys_and_prefixes(
                scope(),
                &["manual".to_owned()],
                &["man".to_owned()],
                None,
                10,
            )
            .unwrap();
        assert_eq!(
            overlapping
                .iter()
                .map(|entry| entry.key.as_ref())
                .collect::<Vec<_>>(),
            vec!["manual", "manual-extra"]
        );
        assert!(
            store
                .entry_page_keys_and_prefixes(scope(), &[], &[], None, 10)
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .entry_page_keys_and_prefixes(scope(), &["bad\nkey".to_owned()], &[], None, 10,)
                .is_err()
        );
    }

    #[test]
    fn entry_summary_pages_merge_multiple_prefixes_without_duplicates() {
        let (_dir, mut store) = store();
        for key in [
            "alpha-one",
            "alpha-two",
            "alphabet",
            "beta",
            "manual",
            " plan",
        ] {
            store.set_entry(scope(), key, "value", None).unwrap();
        }
        let overlapping = vec![
            "alpha-o".to_owned(),
            "alpha".to_owned(),
            "alpha-t".to_owned(),
        ];
        let entries = store
            .entry_summary_page_prefixes(scope(), &overlapping, None, 10)
            .unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.key.as_ref())
                .collect::<Vec<_>>(),
            vec!["alpha-one", "alpha-two", "alphabet"]
        );

        let disjoint = vec!["alpha-o".to_owned(), "beta".to_owned()];
        let entries = store
            .entry_summary_page_prefixes(scope(), &disjoint, None, 10)
            .unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.key.as_ref())
                .collect::<Vec<_>>(),
            vec!["alpha-one", "beta"]
        );
        let entries = store
            .entry_summary_page_prefixes(scope(), &disjoint, Some("alpha-one"), 10)
            .unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.key.as_ref())
                .collect::<Vec<_>>(),
            vec!["beta"]
        );
        assert!(
            store
                .entry_summary_page_prefixes(scope(), &[], None, 10)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .entry_summary_page_prefixes(scope(), &[String::new()], None, 10)
                .unwrap()
                .len(),
            6
        );
        let entries = store
            .entry_summary_page_prefixes(scope(), &[" ".to_owned()], None, 10)
            .unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.key.as_ref())
                .collect::<Vec<_>>(),
            vec![" plan"]
        );
        assert!(
            store
                .entry_summary_page_prefixes(scope(), &["bad\nkey".to_owned()], None, 10)
                .is_err()
        );
    }

    #[test]
    fn brief_handoff_and_updates_round_trip() {
        let (_dir, mut store) = store();
        let brief = store
            .set_brief(
                scope(),
                "build blackboard",
                &["bounded context".to_owned()],
                &["cargo test".to_owned()],
            )
            .unwrap();
        assert_eq!(store.brief(scope()).unwrap().unwrap(), brief);
        let handoff = HandoffRecord {
            worker: labeled_worker("worker-a").0,
            summary: "store implemented".into(),
            changed_files: vec![PathBuf::from("crates/engine/src/context.rs")],
            branch: Some("branch".into()),
            verification_status: VerificationStatus::Ok,
            open_questions: vec!["ship it?".into()],
            updated_at: chrono::Utc::now(),
        };
        store
            .record_handoff(scope(), &handoff, &labeled_worker("worker-a").1)
            .unwrap();
        let loaded = store.handoffs(scope()).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].summary, handoff.summary);
        assert_eq!(loaded[0].changed_files, handoff.changed_files);
        let updates = store.updates_since(scope(), 0, 10).unwrap();
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0].kind, ContextUpdateKind::Brief);
        assert_eq!(updates[1].kind, ContextUpdateKind::Handoff);
    }

    #[test]
    fn merge_brief_preserves_unspecified_fields() {
        let (_dir, mut store) = store();
        store
            .set_brief(
                scope(),
                "first goal",
                &["constraint".to_owned()],
                &["verify".to_owned()],
            )
            .unwrap();
        let merged = store
            .merge_brief(scope(), "second goal", None, None)
            .unwrap();
        assert_eq!(merged.goal.as_ref(), "second goal");
        assert_eq!(merged.constraints, shared_texts(&["constraint".to_owned()]));
        assert_eq!(
            merged.verification_commands,
            shared_texts(&["verify".to_owned()])
        );
    }

    #[test]
    fn preamble_is_bounded_and_omits_values() {
        let (_dir, mut store) = store();
        store
            .set_brief(scope(), "goal", &[], &["verify".to_owned()])
            .unwrap();
        store
            .set_entry(scope(), "secret-contract", "do-not-inject", None)
            .unwrap();
        let preamble = store.render_preamble(scope(), 240).unwrap();
        assert!(preamble.len() <= 240);
        assert!(preamble.contains("Goal: goal"));
        assert!(!preamble.contains("do-not-inject"));
    }

    #[test]
    fn preamble_uses_bounded_single_line_handoff_previews() {
        let (_dir, mut store) = store();
        let handoff = HandoffRecord {
            worker: labeled_worker("worker-a").0,
            summary: shared_text(&format!("start\n{}tail", "x".repeat(200))),
            changed_files: vec![PathBuf::from("large-file-list-not-injected")],
            branch: None,
            verification_status: VerificationStatus::Blocked,
            open_questions: vec!["questions-not-injected".into()],
            updated_at: chrono::Utc::now(),
        };
        store
            .record_handoff(scope(), &handoff, &labeled_worker("worker-a").1)
            .unwrap();
        let preamble = store.render_preamble(scope(), 4096).unwrap();
        assert!(preamble.contains("worker-a [blocked]: start"), "{preamble}");
        assert!(!preamble.contains("tail"), "{preamble}");
        assert!(
            !preamble.contains("large-file-list-not-injected"),
            "{preamble}"
        );
        assert!(!preamble.contains("questions-not-injected"), "{preamble}");
        assert!(!preamble.lines().any(|line| line.len() > 220), "{preamble}");
    }

    #[test]
    fn existing_handoffs_are_migrated_for_preamble_previews() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("context.sqlite3");
        {
            let connection = Connection::open(&database).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE handoffs (
                        scope TEXT NOT NULL,
                        worker TEXT NOT NULL,
                        summary TEXT NOT NULL,
                        changed_files_json TEXT NOT NULL,
                        branch TEXT,
                        verification_status TEXT NOT NULL,
                        open_questions_json TEXT NOT NULL,
                        updated_at INTEGER NOT NULL,
                        PRIMARY KEY (scope, worker)
                    ) STRICT, WITHOUT ROWID;",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO handoffs(
                        scope, worker, summary, changed_files_json, branch,
                        verification_status, open_questions_json, updated_at
                     ) VALUES (?1, 'legacy', 'legacy summary', '[]', NULL, 'ok', '[]', 1)",
                    params![scope().storage_key()],
                )
                .unwrap();
        }
        let store = ContextStore::open(dir.path()).unwrap();
        let preamble = store.render_preamble(scope(), 4096).unwrap();
        assert!(
            preamble.contains("legacy [ok]: legacy summary"),
            "{preamble}"
        );
        assert_eq!(
            store.handoffs(scope()).unwrap()[0].summary,
            shared_text("legacy summary")
        );
    }

    #[test]
    fn incomplete_handoff_preview_migration_is_repaired() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("context.sqlite3");
        {
            let connection = Connection::open(&database).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE handoffs (
                        scope TEXT NOT NULL,
                        worker TEXT NOT NULL,
                        summary TEXT NOT NULL,
                        summary_preview TEXT NOT NULL DEFAULT '',
                        changed_files_json TEXT NOT NULL,
                        branch TEXT,
                        verification_status TEXT NOT NULL,
                        open_questions_json TEXT NOT NULL,
                        updated_at INTEGER NOT NULL,
                        PRIMARY KEY (scope, worker)
                    ) STRICT, WITHOUT ROWID;",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO handoffs(
                        scope, worker, summary, summary_preview, changed_files_json, branch,
                        verification_status, open_questions_json, updated_at
                     ) VALUES (?1, 'legacy', 'repair me', '', '[]', NULL, 'ok', '[]', 1)",
                    params![scope().storage_key()],
                )
                .unwrap();
        }
        let store = ContextStore::open(dir.path()).unwrap();
        let preamble = store.render_preamble(scope(), 4096).unwrap();
        assert!(preamble.contains("legacy [ok]: repair me"), "{preamble}");
    }

    #[test]
    fn preamble_projections_render_the_same_bytes_as_full_records() {
        let (_dir, mut store) = store();
        let scope = scope();
        let constraints: Vec<String> = (0..100)
            .map(|index| format!("constraint-{index:03}-padding"))
            .collect();
        let verification: Vec<String> = (0..100)
            .map(|index| format!("verify-{index:03}-padding"))
            .collect();
        store
            .set_brief(scope, "exact goal", &constraints, &verification)
            .unwrap();
        let globs: Vec<String> = (0..400)
            .map(|index| format!("src/area-{index:03}/**"))
            .collect();
        store
            .set_ownership(
                scope,
                &OwnershipRecord {
                    worker: deterministic_worker_id(&WorkerLabel::new("worker-a")),
                    label: WorkerLabel::new("worker-a"),
                    worktree: PathBuf::from("/tmp/worktree"),
                    branch: None,
                    globs: shared_texts(&globs),
                },
            )
            .unwrap();

        let mut expected = format!("# Shared context\nScope: {scope}\nGoal: exact goal\n");
        expected.push_str("Constraints:\n");
        for constraint in &constraints {
            expected.push_str(&format!("- {constraint}\n"));
        }
        expected.push_str("Verification commands:\n");
        for command in &verification {
            expected.push_str(&format!("- {command}\n"));
        }
        expected.push_str("Owned paths:\n");
        expected.push_str(&format!("- worker-a: {}\n", globs.join(", ")));
        assert!(expected.len() > 8192);

        for max_bytes in [4096, 8192] {
            let preamble = store.render_preamble(scope, max_bytes).unwrap();
            assert_eq!(preamble.len(), max_bytes);
            assert!(
                expected.starts_with(&preamble),
                "rendered preamble diverged from full-record output"
            );
        }
    }

    #[test]
    fn merge_brief_without_optional_sections_omits_empty_preamble_sections() {
        let (_dir, mut store) = store();
        let scope = scope();
        let brief = store.merge_brief(scope, "goal only", None, None).unwrap();
        assert!(brief.constraints.is_empty());
        assert!(brief.verification_commands.is_empty());
        let preamble = store.render_preamble(scope, 4096).unwrap();
        assert!(!preamble.contains("Constraints:"), "{preamble}");
        assert!(!preamble.contains("Verification commands:"), "{preamble}");
        assert!(!preamble.contains("[]"), "{preamble}");
    }

    #[test]
    fn utf8_budget_cut_stops_rendering_instead_of_splicing_sections() {
        let (_dir, mut store) = store();
        let scope = scope();
        store
            .set_brief(
                scope,
                "goal",
                &["constraint-é".to_owned()],
                &["verify".to_owned()],
            )
            .unwrap();

        let full = store.render_preamble(scope, 8192).unwrap();
        let multibyte_start = full
            .char_indices()
            .find(|(_, character)| !character.is_ascii())
            .map(|(index, _)| index)
            .unwrap();
        let max_bytes = multibyte_start + 1;
        let preamble = store.render_preamble(scope, max_bytes).unwrap();
        assert_eq!(preamble, full[..multibyte_start]);
        assert!(!preamble.contains("Verification commands:"), "{preamble}");
    }

    #[test]
    fn filled_larger_preamble_does_not_decode_unused_ownership_rows() {
        let (_dir, mut store) = store();
        let scope = scope();
        store
            .set_brief(scope, &"goal-padding".repeat(1000), &[], &[])
            .unwrap();
        store
            .connection
            .execute(
                "INSERT INTO ownership(
                    scope, worker, worker_label, worktree_path, branch, owned_globs_json,
                    owned_globs_preview_json, updated_at
                 ) VALUES (?1, '00000000-0000-0000-0000-000000000001', 'worker-a', '/tmp/worktree', NULL, 'not-json', '', 1)",
                params![scope.storage_key()],
            )
            .unwrap();

        let preamble = store.render_preamble(scope, 8192).unwrap();
        assert!(preamble.len() <= 8192);
        assert!(preamble.starts_with("# Shared context\n"));
    }

    #[test]
    fn preamble_previews_preserve_repeated_spaces() {
        let (_dir, mut store) = store();
        store
            .set_brief(
                scope(),
                "exact whitespace",
                &[],
                &["printf 'a  b'".to_owned()],
            )
            .unwrap();
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worker: deterministic_worker_id(&WorkerLabel::new("worker-a")),
                    label: WorkerLabel::new("worker-a"),
                    worktree: PathBuf::from("/tmp/worktree"),
                    branch: None,
                    globs: vec!["src/two  spaces/**".into()],
                },
            )
            .unwrap();
        let preamble = store.render_preamble(scope(), 4096).unwrap();
        assert!(preamble.contains("printf 'a  b'"), "{preamble}");
        assert!(preamble.contains("src/two  spaces/**"), "{preamble}");
    }

    #[test]
    fn existing_briefs_and_ownership_are_migrated_for_preamble_previews() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("context.sqlite3");
        {
            let connection = Connection::open(&database).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE briefs (
                        scope TEXT PRIMARY KEY,
                        goal TEXT NOT NULL,
                        constraints_json TEXT NOT NULL,
                        verification_json TEXT NOT NULL,
                        updated_at INTEGER NOT NULL
                    ) STRICT, WITHOUT ROWID;
                    CREATE TABLE ownership (
                        scope TEXT NOT NULL,
                        worker TEXT NOT NULL,
                        worker_label TEXT NOT NULL,
                        worktree_path TEXT NOT NULL,
                        branch TEXT,
                        owned_globs_json TEXT NOT NULL,
                        updated_at INTEGER NOT NULL,
                        PRIMARY KEY (scope, worker)
                    ) STRICT, WITHOUT ROWID;",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO briefs(scope, goal, constraints_json, verification_json, updated_at)
                     VALUES (?1, 'legacy goal', '[\"legacy constraint\"]', '[\"legacy verify\"]', 1)",
                    params![scope().storage_key()],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO ownership(scope, worker, worker_label, worktree_path, branch, owned_globs_json, updated_at)
                     VALUES (?1, '00000000-0000-0000-0000-000000000001', 'legacy-worker', '/tmp/worktree', NULL, '[\"legacy/**\"]', 1)",
                    params![scope().storage_key()],
                )
                .unwrap();
        }
        let store = ContextStore::open(dir.path()).unwrap();
        let preamble = store.render_preamble(scope(), 4096).unwrap();
        assert!(preamble.contains("legacy goal"), "{preamble}");
        assert!(preamble.contains("legacy constraint"), "{preamble}");
        assert!(preamble.contains("legacy verify"), "{preamble}");
        assert!(preamble.contains("legacy-worker: legacy/**"), "{preamble}");
        assert_eq!(
            store.brief(scope()).unwrap().unwrap().goal.as_ref(),
            "legacy goal"
        );
        assert_eq!(
            store.ownership(scope()).unwrap()[0].globs[0].as_ref(),
            "legacy/**"
        );
    }

    #[test]
    fn version_one_workers_are_migrated_to_canonical_ids() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("context.sqlite3");
        {
            let connection = Connection::open(&database).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE entries (
                        scope TEXT NOT NULL,
                        key TEXT NOT NULL,
                        value TEXT NOT NULL,
                        author_worker TEXT,
                        version INTEGER NOT NULL,
                        updated_at INTEGER NOT NULL,
                        PRIMARY KEY (scope, key)
                    ) STRICT, WITHOUT ROWID;
                    CREATE TABLE ownership (
                        scope TEXT NOT NULL,
                        worker TEXT NOT NULL,
                        worktree_path TEXT,
                        branch TEXT,
                        owned_globs_json TEXT NOT NULL,
                        updated_at INTEGER NOT NULL,
                        PRIMARY KEY (scope, worker)
                    ) STRICT, WITHOUT ROWID;
                    CREATE TABLE context_events (
                        id INTEGER PRIMARY KEY,
                        scope TEXT NOT NULL,
                        kind TEXT NOT NULL,
                        key TEXT,
                        worker TEXT,
                        updated_at INTEGER NOT NULL
                    ) STRICT;
                    PRAGMA user_version = 1;",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO entries VALUES (?1, 'contract', 'value', 'worker-a', 1, 0)",
                    params![scope().storage_key()],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO ownership VALUES (?1, 'owner-a', '/tmp/worktree', NULL, '[]', 0)",
                    params![scope().storage_key()],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO context_events(scope, kind, key, worker, updated_at)
                     VALUES (?1, 'entry', 'contract', 'worker-a', 0)",
                    params![scope().storage_key()],
                )
                .unwrap();
        }
        let store = ContextStore::open(dir.path()).unwrap();
        let entry_worker = deterministic_worker_id(&WorkerLabel::new("worker-a"));
        let owner_worker = deterministic_worker_id(&WorkerLabel::new("owner-a"));
        assert_eq!(
            store
                .entry(scope(), "contract")
                .unwrap()
                .unwrap()
                .author_worker,
            Some(entry_worker)
        );
        let ownership = store.ownership(scope()).unwrap();
        assert_eq!(ownership[0].worker, owner_worker);
        assert_eq!(ownership[0].label, WorkerLabel::new("owner-a"));
        assert_eq!(
            store.updates_since(scope(), 0, 10).unwrap()[0].worker,
            Some(entry_worker)
        );
    }

    #[test]
    fn project_preamble_uses_project_scoped_lookup() {
        let (_dir, mut store) = store();
        let project = ProjectId::from_u128(4242);
        let scope = ContextScope::Project(project);
        store.set_entry(scope, "key", "value", None).unwrap();
        let preamble = store.render_preamble(scope, 4096).unwrap();
        assert!(
            preamble.contains(&format!(
                "hyperlattice context get <key> --project {project}"
            )),
            "{preamble}"
        );
    }

    #[test]
    fn scopes_are_isolated() {
        let (_dir, mut store) = store();
        let other = ContextScope::Run(OrchestrationRunId::from_u128(43));
        store.set_entry(scope(), "key", "one", None).unwrap();
        store.set_entry(other, "key", "two", None).unwrap();
        assert_eq!(
            store.entry(scope(), "key").unwrap().unwrap().value.as_ref(),
            "one"
        );
        assert_eq!(
            store.entry(other, "key").unwrap().unwrap().value.as_ref(),
            "two"
        );
        assert_eq!(store.updates_since(scope(), 0, 10).unwrap().len(), 1);
    }

    #[test]
    fn batched_entries_are_versioned_and_visible() {
        let (_dir, mut store) = store();
        let entries = vec![
            ("a".to_owned(), "one".to_owned()),
            ("b".to_owned(), "two".to_owned()),
        ];
        assert_eq!(store.set_entries(scope(), entries, None).unwrap(), 2);
        assert_eq!(
            store.entry(scope(), "a").unwrap().unwrap().value.as_ref(),
            "one"
        );
        assert_eq!(store.updates_since(scope(), 0, 10).unwrap().len(), 2);
        let versions = store
            .fold_entry_keys(scope(), Vec::new(), |mut versions, key, version| {
                versions.push((key.to_owned(), version));
                versions
            })
            .unwrap();
        assert_eq!(versions, vec![("a".to_owned(), 1), ("b".to_owned(), 1)]);
    }

    #[test]
    fn batched_entries_update_the_latest_event_projection() {
        let (_dir, mut store) = store();
        store
            .set_entries(
                scope(),
                vec![("alpha".to_owned(), "first".to_owned())],
                None,
            )
            .unwrap();
        store
            .set_entries(
                scope(),
                vec![
                    ("alpha".to_owned(), "second".to_owned()),
                    ("beta".to_owned(), "value".to_owned()),
                ],
                None,
            )
            .unwrap();

        assert_eq!(store.updates_since(scope(), 0, 10).unwrap().len(), 3);
        let updates = store.coalesced_updates_since(scope(), 0, 10).unwrap();
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0].subject.as_deref(), Some("alpha"));
        assert_eq!(updates[0].sequence, 2);
        assert_eq!(updates[1].subject.as_deref(), Some("beta"));
    }

    #[test]
    fn kind_filtered_updates_skip_other_events_and_resume() {
        let (_dir, mut store) = store();
        store.set_brief(scope(), "goal", &[], &[]).unwrap();
        store.set_entry(scope(), "first", "value", None).unwrap();
        store.set_entry(scope(), "second", "value", None).unwrap();

        let entries = store
            .updates_since_kind(scope(), ContextUpdateKind::Entry, 0, 1)
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].kind, ContextUpdateKind::Entry);
        assert_eq!(entries[0].subject.as_deref(), Some("first"));

        let entries = store
            .updates_since_kind(scope(), ContextUpdateKind::Entry, entries[0].sequence, 10)
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].subject.as_deref(), Some("second"));
    }

    #[test]
    fn coalesced_updates_return_only_latest_subject_events() {
        let (_dir, mut store) = store();
        store.set_brief(scope(), "goal", &[], &[]).unwrap();
        let (worker, _) = labeled_worker("writer");
        store.set_entry(scope(), "alpha", "first", None).unwrap();
        store
            .set_entry(scope(), "alpha", "second", Some(&worker))
            .unwrap();
        store.set_entry(scope(), "beta", "value", None).unwrap();

        let updates = store.coalesced_updates_since(scope(), 0, 10).unwrap();
        assert_eq!(updates.len(), 3);
        assert_eq!(updates[1].subject.as_deref(), Some("alpha"));
        assert_eq!(updates[2].subject.as_deref(), Some("beta"));
        assert!(updates[1].sequence < updates[2].sequence);

        let entries = store
            .coalesced_updates_since_kind(scope(), ContextUpdateKind::Entry, 0, 10)
            .unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].subject.as_deref(), Some("alpha"));
        let after_alpha = entries[0].sequence;
        let entries = store
            .coalesced_updates_since_kind(scope(), ContextUpdateKind::Entry, after_alpha, 10)
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].subject.as_deref(), Some("beta"));
    }

    #[test]
    fn latest_event_projection_is_backfilled_for_existing_databases() {
        let (dir, mut store) = store();
        let (worker, _) = labeled_worker("writer");
        store.set_entry(scope(), "alpha", "first", None).unwrap();
        store
            .set_entry(scope(), "alpha", "second", Some(&worker))
            .unwrap();
        drop(store);
        let connection = rusqlite::Connection::open(dir.path().join("context.sqlite3")).unwrap();
        connection
            .execute_batch(
                "DELETE FROM context_latest_events;
                 DELETE FROM context_migrations WHERE name = 'latest-events-v1';",
            )
            .unwrap();
        drop(connection);

        let store = ContextStore::open(dir.path()).unwrap();
        let updates = store.coalesced_updates_since(scope(), 0, 10).unwrap();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].subject.as_deref(), Some("alpha"));
    }

    #[test]
    fn filtered_update_counts_match_scanned_updates() {
        let (_dir, mut store) = store();
        for (key, value) in [
            ("alpha", "first"),
            ("beta", "skip"),
            ("alpha", "second"),
            ("alpha-two", "value"),
            (" plan", "value"),
        ] {
            store.set_entry(scope(), key, value, None).unwrap();
        }
        let keys = vec!["alpha".to_owned()];
        let prefixes = vec!["alpha-t".to_owned()];

        assert_eq!(
            store
                .count_entry_updates_since_keys_and_prefixes(scope(), &keys, &prefixes, 0)
                .unwrap(),
            3
        );
        assert_eq!(
            store
                .count_coalesced_entry_updates_since_keys_and_prefixes(
                    scope(),
                    &keys,
                    &prefixes,
                    0,
                )
                .unwrap(),
            2
        );
        assert_eq!(
            store
                .count_entry_updates_since_keys_and_prefixes(
                    scope(),
                    &["alpha-two".to_owned()],
                    &["alpha-t".to_owned()],
                    0,
                )
                .unwrap(),
            1
        );
        assert_eq!(
            store
                .count_entry_updates_since_keys_and_prefixes(scope(), &[], &[" ".to_owned()], 0)
                .unwrap(),
            1
        );
        assert_eq!(
            store
                .count_entry_updates_since_keys_and_prefixes(scope(), &[], &[String::new()], 0)
                .unwrap(),
            5
        );
        assert_eq!(
            store
                .count_entry_updates_since_keys_and_prefixes(scope(), &keys, &prefixes, 2)
                .unwrap(),
            2
        );
        assert!(
            store
                .count_entry_updates_since_keys_and_prefixes(
                    scope(),
                    &["bad\nkey".to_owned()],
                    &[],
                    0,
                )
                .is_err()
        );
    }

    #[test]
    fn filtered_update_counts_cover_kind_and_worker_streams() {
        let (_dir, mut store) = store();
        store.set_brief(scope(), "goal", &[], &[]).unwrap();
        store.set_entry(scope(), "key", "value", None).unwrap();
        let (worker, label) = labeled_worker("worker-a");
        for summary in ["first", "second"] {
            let handoff = HandoffRecord {
                worker,
                summary: summary.into(),
                changed_files: vec![],
                branch: None,
                verification_status: VerificationStatus::Ok,
                open_questions: vec![],
                updated_at: chrono::Utc::now(),
            };
            store.record_handoff(scope(), &handoff, &label).unwrap();
        }

        assert_eq!(store.count_updates_since(scope(), 0).unwrap(), 4);
        assert_eq!(store.count_coalesced_updates_since(scope(), 0).unwrap(), 3);
        assert_eq!(
            store
                .count_updates_since_kinds(
                    scope(),
                    &[ContextUpdateKind::Brief, ContextUpdateKind::Entry],
                    0,
                )
                .unwrap(),
            2
        );
        assert_eq!(
            store
                .count_updates_since_worker_kinds(
                    scope(),
                    &[ContextUpdateKind::Handoff],
                    &[worker],
                    0,
                )
                .unwrap(),
            2
        );
        assert_eq!(
            store
                .count_coalesced_updates_since_worker_kinds(
                    scope(),
                    &[ContextUpdateKind::Handoff],
                    &[worker],
                    0,
                )
                .unwrap(),
            1
        );
        assert!(
            store
                .count_updates_since_worker_kinds(
                    scope(),
                    &[ContextUpdateKind::Entry],
                    &[worker],
                    0,
                )
                .is_err()
        );
    }

    #[test]
    fn multi_kind_updates_merge_requested_kinds() {
        let (_dir, mut store) = store();
        store.set_brief(scope(), "goal", &[], &[]).unwrap();
        store.set_entry(scope(), "key", "value", None).unwrap();
        let (worker, label) = labeled_worker("worker-a");
        for summary in ["first", "second"] {
            let handoff = HandoffRecord {
                worker,
                summary: summary.into(),
                changed_files: vec![],
                branch: None,
                verification_status: VerificationStatus::Ok,
                open_questions: vec![],
                updated_at: chrono::Utc::now(),
            };
            store.record_handoff(scope(), &handoff, &label).unwrap();
            if summary == "first" {
                let ownership = OwnershipRecord {
                    worker,
                    label: label.clone(),
                    worktree: PathBuf::from("/tmp/worktree"),
                    branch: None,
                    globs: vec![],
                };
                store.set_ownership(scope(), &ownership).unwrap();
                store.set_entry(scope(), "other", "skip", None).unwrap();
            }
        }
        let kinds = vec![
            ContextUpdateKind::Ownership,
            ContextUpdateKind::Handoff,
            ContextUpdateKind::Ownership,
        ];

        let updates = store.updates_since_kinds(scope(), &kinds, 0, 10).unwrap();
        assert_eq!(
            updates
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![3, 4, 6]
        );
        let updates = store.updates_since_kinds(scope(), &kinds, 0, 2).unwrap();
        assert_eq!(
            updates
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![3, 4]
        );
        let updates = store
            .coalesced_updates_since_kinds(scope(), &kinds, 0, 10)
            .unwrap();
        assert_eq!(
            updates
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![4, 6]
        );
        assert!(
            store
                .updates_since_kinds(scope(), &[], 0, 10)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn worker_filtered_updates_match_handoff_and_ownership_subjects() {
        let (_dir, mut store) = store();
        let (worker_a, label_a) = labeled_worker("worker-a");
        let (worker_b, label_b) = labeled_worker("worker-b");
        for (worker, label, summary) in [
            (worker_a, &label_a, "first a"),
            (worker_b, &label_b, "first b"),
            (worker_a, &label_a, "second a"),
        ] {
            let handoff = HandoffRecord {
                worker,
                summary: summary.into(),
                changed_files: vec![],
                branch: None,
                verification_status: VerificationStatus::Ok,
                open_questions: vec![],
                updated_at: chrono::Utc::now(),
            };
            store.record_handoff(scope(), &handoff, label).unwrap();
        }
        for (worker, label) in [
            (worker_a, &label_a),
            (worker_b, &label_b),
            (worker_a, &label_a),
        ] {
            let ownership = OwnershipRecord {
                worker,
                label: label.clone(),
                worktree: PathBuf::from("/tmp/worktree"),
                branch: None,
                globs: vec![],
            };
            store.set_ownership(scope(), &ownership).unwrap();
        }

        let handoffs = store
            .worker_updates_since(scope(), ContextUpdateKind::Handoff, worker_a, 0, 10)
            .unwrap();
        assert_eq!(
            handoffs
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![1, 3]
        );
        assert!(
            handoffs
                .iter()
                .all(|update| update.worker == Some(worker_a))
        );
        let handoffs = store
            .coalesced_worker_updates_since(scope(), ContextUpdateKind::Handoff, worker_a, 0, 10)
            .unwrap();
        assert_eq!(handoffs.len(), 1);
        assert_eq!(handoffs[0].sequence, 3);
        let ownership = store
            .worker_updates_since(scope(), ContextUpdateKind::Ownership, worker_a, 0, 10)
            .unwrap();
        assert_eq!(
            ownership
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![4, 6]
        );
        let ownership = store
            .coalesced_worker_updates_since(scope(), ContextUpdateKind::Ownership, worker_a, 0, 10)
            .unwrap();
        assert_eq!(ownership.len(), 1);
        assert_eq!(ownership[0].sequence, 6);
        assert!(
            store
                .worker_updates_since(scope(), ContextUpdateKind::Entry, worker_a, 0, 10)
                .is_err()
        );
    }

    #[test]
    fn worker_filtered_updates_canonicalize_legacy_uppercase_event_workers() {
        let (dir, store) = store();
        drop(store);
        let database = dir.path().join("context.sqlite3");
        let connection = Connection::open(&database).unwrap();
        let uppercase = uuid::Uuid::from_u128(0xab).to_string().to_uppercase();
        connection
            .execute(
                "INSERT INTO context_events(scope, kind, key, worker, updated_at)
                 VALUES (?1, 'handoff', NULL, ?2, 0)",
                params![scope().storage_key(), uppercase],
            )
            .unwrap();
        connection
            .execute(
                "DELETE FROM context_migrations WHERE name = 'canonical-event-workers-v1'",
                [],
            )
            .unwrap();
        drop(connection);

        let store = ContextStore::open_database(&database).unwrap();
        let worker = WorkerId::from_u128(0xab);
        let updates = store
            .worker_updates_since(scope(), ContextUpdateKind::Handoff, worker, 0, 10)
            .unwrap();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].worker, Some(worker));
        let updates = store
            .coalesced_worker_updates_since(scope(), ContextUpdateKind::Handoff, worker, 0, 10)
            .unwrap();
        assert_eq!(updates.len(), 1);
    }

    #[test]
    fn key_filtered_updates_use_exact_entry_subjects() {
        let (_dir, mut store) = store();
        store.set_entry(scope(), "alpha", "first", None).unwrap();
        store.set_entry(scope(), "beta", "value", None).unwrap();
        store.set_entry(scope(), "alpha", "second", None).unwrap();

        let updates = store.entry_updates_since(scope(), "alpha", 0, 10).unwrap();
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0].sequence, 1);
        assert_eq!(updates[1].sequence, 3);
        assert!(
            updates
                .iter()
                .all(|update| update.subject.as_deref() == Some("alpha"))
        );

        let updates = store.entry_updates_since(scope(), "alpha", 1, 10).unwrap();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].sequence, 3);

        let updates = store
            .coalesced_entry_updates_since(scope(), "alpha", 0, 10)
            .unwrap();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].sequence, 3);
        assert!(
            store
                .coalesced_entry_updates_since(scope(), "alpha", 3, 10)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn worker_kind_updates_merge_requested_matrix() {
        let (_dir, mut store) = store();
        let (worker_a, label_a) = labeled_worker("worker-a");
        let (worker_b, label_b) = labeled_worker("worker-b");
        let (worker_c, label_c) = labeled_worker("worker-c");
        for (worker, label) in [
            (worker_a, &label_a),
            (worker_b, &label_b),
            (worker_c, &label_c),
        ] {
            let ownership = OwnershipRecord {
                worker,
                label: label.clone(),
                worktree: PathBuf::from("/tmp/worktree"),
                branch: None,
                globs: vec![],
            };
            store.set_ownership(scope(), &ownership).unwrap();
            let handoff = HandoffRecord {
                worker,
                summary: "first".into(),
                changed_files: vec![],
                branch: None,
                verification_status: VerificationStatus::Ok,
                open_questions: vec![],
                updated_at: chrono::Utc::now(),
            };
            store.record_handoff(scope(), &handoff, label).unwrap();
        }
        for (worker, label) in [(worker_a, &label_a), (worker_b, &label_b)] {
            let ownership = OwnershipRecord {
                worker,
                label: label.clone(),
                worktree: PathBuf::from("/tmp/worktree"),
                branch: None,
                globs: vec!["src/**".into()],
            };
            store.set_ownership(scope(), &ownership).unwrap();
            let handoff = HandoffRecord {
                worker,
                summary: "second".into(),
                changed_files: vec![],
                branch: None,
                verification_status: VerificationStatus::Ok,
                open_questions: vec![],
                updated_at: chrono::Utc::now(),
            };
            store.record_handoff(scope(), &handoff, label).unwrap();
        }
        let kinds = vec![
            ContextUpdateKind::Ownership,
            ContextUpdateKind::Handoff,
            ContextUpdateKind::Ownership,
        ];
        let workers = vec![worker_a, worker_b, worker_a];

        let updates = store
            .updates_since_worker_kinds(scope(), &kinds, &workers, 0, 20)
            .unwrap();
        assert_eq!(
            updates
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 7, 8, 9, 10]
        );
        assert!(
            updates.iter().all(|update| {
                update.worker == Some(worker_a) || update.worker == Some(worker_b)
            })
        );
        let updates = store
            .updates_since_worker_kinds(scope(), &kinds, &workers, 0, 4)
            .unwrap();
        assert_eq!(
            updates
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );
        let updates = store
            .coalesced_updates_since_worker_kinds(scope(), &kinds, &workers, 0, 20)
            .unwrap();
        assert_eq!(
            updates
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![7, 8, 9, 10]
        );
        assert!(
            store
                .updates_since_worker_kinds(scope(), &[], &workers, 0, 10)
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .updates_since_worker_kinds(scope(), &[ContextUpdateKind::Entry], &workers, 0, 10)
                .is_err()
        );
    }

    #[test]
    fn multi_worker_updates_merge_requested_workers() {
        let (_dir, mut store) = store();
        let (worker_a, label_a) = labeled_worker("worker-a");
        let (worker_b, label_b) = labeled_worker("worker-b");
        let (worker_c, label_c) = labeled_worker("worker-c");
        for (worker, label) in [
            (worker_a, &label_a),
            (worker_b, &label_b),
            (worker_c, &label_c),
            (worker_a, &label_a),
            (worker_b, &label_b),
        ] {
            let handoff = HandoffRecord {
                worker,
                summary: "update".into(),
                changed_files: vec![],
                branch: None,
                verification_status: VerificationStatus::Ok,
                open_questions: vec![],
                updated_at: chrono::Utc::now(),
            };
            store.record_handoff(scope(), &handoff, label).unwrap();
        }
        let workers = vec![worker_a, worker_b, worker_a];

        let updates = store
            .updates_since_workers(scope(), ContextUpdateKind::Handoff, &workers, 0, 10)
            .unwrap();
        assert_eq!(
            updates
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![1, 2, 4, 5]
        );
        assert!(
            updates.iter().all(|update| {
                update.worker == Some(worker_a) || update.worker == Some(worker_b)
            })
        );
        let updates = store
            .updates_since_workers(scope(), ContextUpdateKind::Handoff, &workers, 0, 3)
            .unwrap();
        assert_eq!(
            updates
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![1, 2, 4]
        );
        let updates = store
            .coalesced_updates_since_workers(scope(), ContextUpdateKind::Handoff, &workers, 0, 10)
            .unwrap();
        assert_eq!(
            updates
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![4, 5]
        );
        assert!(
            store
                .updates_since_workers(scope(), ContextUpdateKind::Handoff, &[], 0, 10)
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .updates_since_workers(scope(), ContextUpdateKind::Entry, &workers, 0, 10)
                .is_err()
        );
    }

    #[test]
    fn cursors_above_the_sqlite_row_id_range_do_not_replay_old_events() {
        let (_dir, mut store) = store();
        store
            .set_entry(scope(), "build/job", "ready", None)
            .unwrap();
        store.set_entry(scope(), "manual", "ready", None).unwrap();
        let keys = vec!["manual".to_owned()];
        let prefixes = vec!["build/".to_owned()];
        assert!(
            store
                .entry_updates_since_keys_and_prefixes(scope(), &keys, &prefixes, u64::MAX, 10)
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .coalesced_entry_updates_since_keys_and_prefixes(
                    scope(),
                    &keys,
                    &prefixes,
                    u64::MAX,
                    10
                )
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .count_entry_updates_since_keys_and_prefixes(scope(), &keys, &prefixes, u64::MAX)
                .unwrap(),
            0
        );
        assert_eq!(
            store
                .count_coalesced_entry_updates_since_keys_and_prefixes(
                    scope(),
                    &keys,
                    &prefixes,
                    u64::MAX
                )
                .unwrap(),
            0
        );
    }

    #[test]
    fn prefix_pages_preserve_order_across_sparse_and_broad_filters() {
        let (_dir, mut store) = store();
        for index in (0..110).rev() {
            store
                .set_entry(scope(), &format!("任务/{index:03}"), "value", None)
                .unwrap();
        }
        store.set_entry(scope(), "other", "skip", None).unwrap();
        store.set_entry(scope(), "任务/030", "new", None).unwrap();
        store.set_entry(scope(), "manual", "keep", None).unwrap();
        let keys = vec!["任务/001".to_owned(), "manual".to_owned()];
        let prefixes = vec![
            "任务/0".to_owned(),
            "任务/".to_owned(),
            "任务/00".to_owned(),
        ];
        for coalesced in [false, true] {
            let mut cursor = 7;
            let mut seen = Vec::new();
            loop {
                let page = if coalesced {
                    store.coalesced_entry_updates_since_keys_and_prefixes(
                        scope(),
                        &keys,
                        &prefixes,
                        cursor,
                        9,
                    )
                } else {
                    store.entry_updates_since_keys_and_prefixes(
                        scope(),
                        &keys,
                        &prefixes,
                        cursor,
                        9,
                    )
                }
                .unwrap();
                let Some(last) = page.last() else { break };
                assert!(last.sequence > cursor && page.len() <= 9);
                cursor = last.sequence;
                seen.extend(page.iter().map(|event| event.sequence));
            }
            let mut expected: Vec<_> = (8..=110).filter(|id| !coalesced || *id != 80).collect();
            expected.extend([112, 113]);
            assert_eq!(seen, expected);
            let count = if coalesced {
                store.count_coalesced_entry_updates_since_keys_and_prefixes(
                    scope(),
                    &keys,
                    &prefixes,
                    7,
                )
            } else {
                store.count_entry_updates_since_keys_and_prefixes(scope(), &keys, &prefixes, 7)
            }
            .unwrap();
            assert_eq!(count, seen.len() as u64);
        }
        let page = store
            .entry_updates_since_prefix(scope(), "任务/030", 0, 2)
            .unwrap();
        assert_eq!([page[0].sequence, page[1].sequence], [80, 112]);
        assert!(
            store
                .entry_updates_since_prefix(scope(), "任务/", 0, 0)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn multi_prefix_filtered_updates_merge_without_duplicate_events() {
        let (_dir, mut store) = store();
        for (key, value) in [
            ("alpha-one", "first"),
            ("beta", "skip"),
            ("alpha-two", "first"),
            ("alpha-one", "second"),
            ("alpha-two", "second"),
        ] {
            store.set_entry(scope(), key, value, None).unwrap();
        }
        let prefixes = vec!["alpha".to_owned(), "alpha-o".to_owned(), "alpha".to_owned()];

        let updates = store
            .entry_updates_since_prefixes(scope(), &prefixes, 0, 10)
            .unwrap();
        assert_eq!(
            updates
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![1, 3, 4, 5]
        );
        assert!(updates.iter().all(|update| {
            update
                .subject
                .as_deref()
                .is_some_and(|key| key.starts_with("alpha"))
        }));
        let updates = store
            .entry_updates_since_prefixes(scope(), &prefixes, 0, 3)
            .unwrap();
        assert_eq!(
            updates
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![1, 3, 4]
        );
        let updates = store
            .coalesced_entry_updates_since_prefixes(scope(), &prefixes, 0, 10)
            .unwrap();
        assert_eq!(
            updates
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![4, 5]
        );
        assert!(
            store
                .entry_updates_since_prefixes(scope(), &[], 0, 10)
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .entry_updates_since_prefixes(scope(), &["bad\nkey".to_owned()], 0, 10)
                .is_err()
        );
    }

    #[test]
    fn multi_prefix_filtered_updates_allow_whitespace_only_prefixes() {
        let (_dir, mut store) = store();
        store.set_entry(scope(), " plan", "value", None).unwrap();
        store.set_entry(scope(), "alpha", "skip", None).unwrap();
        let prefixes = vec![" ".to_owned(), "zz".to_owned()];

        let updates = store
            .entry_updates_since_prefixes(scope(), &prefixes, 0, 10)
            .unwrap();
        assert_eq!(
            updates
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![1]
        );
    }

    #[test]
    fn key_and_prefix_updates_merge_union_without_duplicates() {
        let (_dir, mut store) = store();
        for (key, value) in [
            ("manual", "first"),
            ("beta", "skip"),
            ("alpha-one", "first"),
            ("alpha-two", "first"),
            ("manual", "second"),
            ("alpha-one", "second"),
            (" plan", "value"),
        ] {
            store.set_entry(scope(), key, value, None).unwrap();
        }
        let keys = vec![
            "manual".to_owned(),
            "alpha-one".to_owned(),
            "manual".to_owned(),
        ];
        let prefixes = vec!["alpha".to_owned(), "alpha".to_owned()];

        let updates = store
            .entry_updates_since_keys_and_prefixes(scope(), &keys, &prefixes, 0, 10)
            .unwrap();
        assert_eq!(
            updates
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![1, 3, 4, 5, 6]
        );
        let updates = store
            .entry_updates_since_keys_and_prefixes(scope(), &keys, &prefixes, 0, 4)
            .unwrap();
        assert_eq!(
            updates
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![1, 3, 4, 5]
        );
        let updates = store
            .coalesced_entry_updates_since_keys_and_prefixes(scope(), &keys, &prefixes, 0, 10)
            .unwrap();
        assert_eq!(
            updates
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![4, 5, 6]
        );
        let all_entries = store
            .entry_updates_since_keys_and_prefixes(scope(), &keys, &[String::new()], 0, 10)
            .unwrap();
        assert_eq!(all_entries.len(), 7);
        assert!(
            store
                .entry_updates_since_keys_and_prefixes(scope(), &[], &[], 0, 10)
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .entry_updates_since_keys_and_prefixes(
                    scope(),
                    &["bad\nkey".to_owned()],
                    &prefixes,
                    0,
                    10,
                )
                .is_err()
        );

        let whitespace = store
            .entry_updates_since_keys_and_prefixes(scope(), &[], &[" ".to_owned()], 0, 10)
            .unwrap();
        assert_eq!(
            whitespace
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![7]
        );
    }

    #[test]
    fn multi_key_filtered_updates_merge_requested_keys() {
        let (_dir, mut store) = store();
        for (key, value) in [
            ("alpha", "first"),
            ("beta", "first"),
            ("gamma", "skip"),
            ("alpha", "second"),
            ("beta", "second"),
        ] {
            store.set_entry(scope(), key, value, None).unwrap();
        }
        let keys = vec!["alpha".to_owned(), "beta".to_owned(), "alpha".to_owned()];

        let updates = store
            .entry_updates_since_keys(scope(), &keys, 0, 10)
            .unwrap();
        assert_eq!(
            updates
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![1, 2, 4, 5]
        );
        assert!(updates.iter().all(|update| {
            update
                .subject
                .as_deref()
                .is_some_and(|key| key == "alpha" || key == "beta")
        }));
        let updates = store
            .entry_updates_since_keys(scope(), &keys, 0, 3)
            .unwrap();
        assert_eq!(
            updates
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![1, 2, 4]
        );
        let updates = store
            .coalesced_entry_updates_since_keys(scope(), &keys, 0, 10)
            .unwrap();
        assert_eq!(
            updates
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![4, 5]
        );
        assert!(
            store
                .entry_updates_since_keys(scope(), &[], 0, 10)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn prefix_filtered_updates_match_entry_key_ranges() {
        let (_dir, mut store) = store();
        store.set_entry(scope(), "alpha", "first", None).unwrap();
        store.set_entry(scope(), "beta", "value", None).unwrap();
        store.set_entry(scope(), "alpha", "second", None).unwrap();
        store.set_entry(scope(), "alphabet", "value", None).unwrap();

        let updates = store
            .entry_updates_since_prefix(scope(), "alpha", 0, 10)
            .unwrap();
        assert_eq!(updates.len(), 3);
        assert_eq!(
            updates
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![1, 3, 4]
        );
        assert!(updates.iter().all(|update| {
            update
                .subject
                .as_deref()
                .is_some_and(|key| key.starts_with("alpha"))
        }));

        let updates = store
            .coalesced_entry_updates_since_prefix(scope(), "alpha", 0, 10)
            .unwrap();
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0].subject.as_deref(), Some("alpha"));
        assert_eq!(updates[0].sequence, 3);
        assert_eq!(updates[1].subject.as_deref(), Some("alphabet"));

        let updates = store
            .entry_updates_since_prefix(scope(), "", 0, 10)
            .unwrap();
        assert_eq!(updates.len(), 4);
    }

    #[test]
    fn prefix_filtered_updates_allow_whitespace_only_prefixes() {
        let (_dir, mut store) = store();
        store.set_entry(scope(), " plan", "value", None).unwrap();
        store.set_entry(scope(), "alpha", "skip", None).unwrap();

        let updates = store
            .entry_updates_since_prefix(scope(), " ", 0, 10)
            .unwrap();
        assert_eq!(
            updates
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![1]
        );
        assert!(
            store
                .entry_updates_since_prefix(scope(), "bad\nprefix", 0, 10)
                .is_err()
        );
    }

    #[test]
    fn prefix_filtered_updates_merge_key_streams_by_sequence() {
        let (_dir, mut store) = store();
        for index in 0..12 {
            let key = if index % 2 == 0 { "aa" } else { "ab" };
            store
                .set_entry(scope(), key, &index.to_string(), None)
                .unwrap();
        }

        let updates = store
            .entry_updates_since_prefix(scope(), "a", 0, 4)
            .unwrap();
        assert_eq!(
            updates
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );
        let updates = store
            .entry_updates_since_prefix(scope(), "a", 4, 4)
            .unwrap();
        assert_eq!(
            updates
                .iter()
                .map(|update| update.sequence)
                .collect::<Vec<_>>(),
            vec![5, 6, 7, 8]
        );
    }

    #[test]
    fn update_prefix_successor_bounds_unicode_prefixes() {
        assert_eq!(update_prefix_successor("alpha"), Some("alphb".to_owned()));
        assert_eq!(update_prefix_successor("a\u{10ffff}"), Some("b".to_owned()));
        assert_eq!(update_prefix_successor("\u{10ffff}"), None);
    }

    #[test]
    fn ownership_round_trip() {
        let (_dir, mut store) = store();
        let (worker, label) = labeled_worker("worker-a");
        let ownership = OwnershipRecord {
            worker,
            label,
            worktree: PathBuf::from("/tmp/worktree"),
            branch: Some("worker-a".into()),
            globs: vec!["crates/engine/**".into()],
        };
        store.set_ownership(scope(), &ownership).unwrap();
        let loaded = store.ownership(scope()).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].worker, ownership.worker);
        assert_eq!(loaded[0].worktree, ownership.worktree);
        assert_eq!(loaded[0].globs, ownership.globs);
        assert_eq!(
            store.updates_since(scope(), 0, 10).unwrap()[0].kind,
            ContextUpdateKind::Ownership
        );
    }

    #[test]
    fn preamble_text_replaces_unicode_line_separators() {
        assert_eq!(
            sanitize_preamble_text("start\u{2028}middle\u{2029}end"),
            "start middle end"
        );
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_ownership_worktrees_are_rejected() {
        use std::os::unix::ffi::OsStringExt;

        let (_dir, mut store) = store();
        let (worker, label) = labeled_worker("worker-a");
        let ownership = OwnershipRecord {
            worker,
            label,
            worktree: PathBuf::from(std::ffi::OsString::from_vec(vec![b'/', 0xff])),
            branch: None,
            globs: vec!["crates/**".into()],
        };
        assert!(store.set_ownership(scope(), &ownership).is_err());
        assert!(store.ownership(scope()).unwrap().is_empty());
    }

    #[test]
    fn concurrent_writers_commit_all_entries() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_owned();
        let mut handles = Vec::new();
        for writer in 0..4 {
            let root = root.clone();
            handles.push(std::thread::spawn(move || {
                let mut store = ContextStore::open(&root).unwrap();
                let label = WorkerLabel::new(format!("writer-{writer}"));
                let worker = deterministic_worker_id(&label);
                for index in 0..50 {
                    store
                        .set_entry(
                            scope(),
                            &format!("writer-{writer}-{index}"),
                            "value",
                            Some(&worker),
                        )
                        .unwrap();
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        let store = ContextStore::open(&root).unwrap();
        assert_eq!(store.entries(scope()).unwrap().len(), 200);
        assert_eq!(store.latest_sequence(scope()).unwrap(), 200);
    }

    #[test]
    fn stats_count_scope_data_without_loading_payloads() {
        let (_dir, mut store) = store();
        store.set_brief(scope(), "goal", &[], &[]).unwrap();
        store.set_entry(scope(), "first", "value", None).unwrap();
        store.set_entry(scope(), "second", "value", None).unwrap();

        let stats = store.stats(scope()).unwrap();
        assert_eq!(stats.entries, 2);
        assert_eq!(stats.handoffs, 0);
        assert_eq!(stats.ownership, 0);
        assert_eq!(stats.latest_sequence, 3);
        assert!(stats.has_brief);
    }

    #[test]
    fn invalid_keys_are_rejected() {
        let (_dir, mut store) = store();
        assert!(store.set_entry(scope(), "", "value", None).is_err());
        assert!(store.set_entry(scope(), "bad\nkey", "value", None).is_err());
    }

    #[test]
    fn updates_after_sqlite_sequence_range_are_empty() {
        let (_dir, mut store) = store();
        store.set_entry(scope(), "key", "value", None).unwrap();
        assert!(
            store
                .updates_since(scope(), i64::MAX as u64 + 1, 10)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn nil_worker_ids_are_rejected_for_worker_owned_records() {
        let (_dir, mut store) = store();
        let nil = WorkerId::from_u128(0);
        assert!(
            store
                .set_entry(scope(), "key", "value", Some(&nil))
                .is_err()
        );
        assert!(
            store
                .set_entries(
                    scope(),
                    vec![("key".to_owned(), "value".to_owned())],
                    Some(&nil)
                )
                .is_err()
        );
        let handoff = HandoffRecord {
            worker: nil,
            summary: "summary".into(),
            changed_files: vec![],
            branch: None,
            verification_status: VerificationStatus::Ok,
            open_questions: vec![],
            updated_at: chrono::Utc::now(),
        };
        assert!(
            store
                .record_handoff(scope(), &handoff, &WorkerLabel::new("worker"))
                .is_err()
        );
        let ownership = OwnershipRecord {
            worker: nil,
            label: WorkerLabel::new("worker"),
            worktree: PathBuf::from("/tmp/worktree"),
            branch: None,
            globs: vec![],
        };
        assert!(store.set_ownership(scope(), &ownership).is_err());
    }

    #[test]
    fn preamble_sanitizes_multiline_and_control_fields() {
        let (_dir, mut store) = store();
        store
            .set_brief(
                scope(),
                "goal\nINJECTED\u{7}",
                &["constraint\nINJECTED".to_owned()],
                &["verify\u{1b}[2J".to_owned()],
            )
            .unwrap();
        let handoff = HandoffRecord {
            worker: labeled_worker("worker-a").0,
            summary: "done\nINJECTED".into(),
            changed_files: vec![],
            branch: None,
            verification_status: VerificationStatus::Ok,
            open_questions: vec![],
            updated_at: chrono::Utc::now(),
        };
        store
            .record_handoff(scope(), &handoff, &WorkerLabel::new("worker\nINJECTED"))
            .unwrap();
        let ownership = OwnershipRecord {
            worker: labeled_worker("owner").0,
            label: WorkerLabel::new("owner\nINJECTED"),
            worktree: PathBuf::from("/tmp/worktree"),
            branch: None,
            globs: vec!["src/**\nINJECTED".into()],
        };
        store.set_ownership(scope(), &ownership).unwrap();
        let preamble = store.render_preamble(scope(), 4096).unwrap();
        assert!(!preamble.contains('\u{7}'), "{preamble:?}");
        assert!(!preamble.contains('\u{1b}'), "{preamble:?}");
        assert!(
            !preamble.lines().any(|line| line == "INJECTED"),
            "{preamble}"
        );
    }

    #[test]
    fn handoff_preamble_index_includes_worker_label() {
        let (dir, _store) = store();
        let connection = Connection::open(dir.path().join("context.sqlite3")).unwrap();
        let mut statement = connection
            .prepare("PRAGMA index_xinfo('handoffs_scope_preamble')")
            .unwrap();
        let columns = statement
            .query_map([], |row| row.get::<_, Option<String>>(2))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert!(
            columns.contains(&Some("worker_label".to_owned())),
            "{columns:?}"
        );
    }
}

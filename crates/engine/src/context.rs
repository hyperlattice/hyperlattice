#![allow(unused_imports)]
use hl_core::{
    ContextEntry, ContextScope, ContextUpdate, ContextUpdateKind, HandoffRecord, OwnershipRecord,
    RunBrief, SharedContext, SharedText, VerificationStatus, WorkerId, WorkerLabel,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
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
        rendered.push_str(command);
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
        rendered.push_str(value.as_ref());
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
                byte_preview(&row.get::<_, String>(1)?, PREAMBLE_PROJECTION_PREVIEW_BYTES),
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

pub(super) fn validate_key(key: &str) -> Result<()> {
    if key.trim().is_empty() {
        return Err(invalid("context key cannot be empty"));
    }
    if key.chars().any(char::is_control) {
        return Err(invalid("context key cannot contain control characters"));
    }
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
    transaction
        .prepare_cached(
            "INSERT INTO context_events(scope, kind, key, worker, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?
        .execute(params![
            scope,
            update_kind_name(kind),
            key,
            worker,
            updated_at
        ])?;
    Ok(())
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
    text.split_whitespace().collect::<Vec<_>>().join(" ")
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
    fn invalid_keys_are_rejected() {
        let (_dir, mut store) = store();
        assert!(store.set_entry(scope(), "", "value", None).is_err());
        assert!(store.set_entry(scope(), "bad\nkey", "value", None).is_err());
    }
}

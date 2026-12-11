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

pub(super) fn validate_key_prefix(prefix: &str) -> Result<()> {
    if prefix.chars().any(char::is_control) {
        return Err(invalid(
            "context key prefix cannot contain control characters",
        ));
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

pub(super) fn push_bounded(output: &mut String, text: &str, max_bytes: usize) {
    let remaining = max_bytes.saturating_sub(output.len());
    if remaining == 0 {
        return;
    }
    if text.len() <= remaining {
        output.push_str(text);
        return;
    }
    let mut end = remaining;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    output.push_str(&text[..end]);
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

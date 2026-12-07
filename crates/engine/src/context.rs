#![allow(unused_imports)]
use hl_core::{
    ContextEntry, ContextScope, ContextUpdate, ContextUpdateKind, HandoffRecord, OwnershipRecord,
    RunBrief, SharedContext, SharedText, VerificationStatus, WorkerId, WorkerLabel,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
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
pub(super) const BRIEF_PREAMBLE_PREVIEW_BYTES: usize = 16384;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct HandoffPreview {
    pub worker: WorkerId,
    pub label: WorkerLabel,
    pub verification_status: VerificationStatus,
    pub summary_preview: String,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ContextEntryPreview {
    pub key: String,
    pub value_preview: String,
    pub author_worker: Option<WorkerId>,
    pub version: u64,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OwnershipOverlap {
    pub worker: WorkerId,
    pub label: WorkerLabel,
    pub owned_glob: String,
    pub requested_glob: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OwnershipEditOverlap {
    pub worker: WorkerId,
    pub label: WorkerLabel,
    pub owned_glob: String,
    pub changed_file: String,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextEntryMetadata {
    pub author_worker: Option<WorkerId>,
    pub version: u64,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffStreamMetadata {
    pub worker: WorkerId,
    pub changed_files: Vec<PathBuf>,
    pub branch: Option<SharedText>,
    pub verification_status: VerificationStatus,
    pub open_questions: Vec<SharedText>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnershipStreamRecord {
    pub worker: WorkerId,
    pub label: WorkerLabel,
    pub worktree: PathBuf,
    pub branch: Option<SharedText>,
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

pub(super) fn brief_item_preview(value: &str) -> String {
    cap_utf8(value, BRIEF_PREAMBLE_PREVIEW_BYTES + 1).to_owned()
}

pub(super) fn replace_brief_items(
    connection: &Connection,
    scope_key: &str,
    kind: &str,
    values: &[String],
) -> Result<()> {
    connection.execute(
        "DELETE FROM brief_items WHERE scope = ?1 AND kind = ?2",
        params![scope_key, kind],
    )?;
    connection.execute(
        "DELETE FROM brief_item_previews WHERE scope = ?1 AND kind = ?2",
        params![scope_key, kind],
    )?;
    let mut insert = connection.prepare_cached(
        "INSERT INTO brief_items(scope, kind, item_index, value)
         VALUES (?1, ?2, ?3, ?4)",
    )?;
    let mut insert_preview = connection.prepare_cached(
        "INSERT INTO brief_item_previews(scope, kind, item_index, value_preview)
         VALUES (?1, ?2, ?3, ?4)",
    )?;
    for (index, value) in values.iter().enumerate() {
        let index = index as i64;
        insert.execute(params![scope_key, kind, index, value])?;
        insert_preview.execute(params![scope_key, kind, index, brief_item_preview(value)])?;
        insert_brief_item_chunks(connection, scope_key, kind, index, value)?;
    }
    Ok(())
}

pub(super) fn brief_item_values(
    connection: &Connection,
    scope_key: &str,
    kind: &str,
) -> Result<Vec<String>> {
    let mut statement = connection.prepare_cached(
        "SELECT value FROM brief_items
         WHERE scope = ?1 AND kind = ?2 ORDER BY item_index",
    )?;
    let rows = statement.query_map(params![scope_key, kind], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

pub(super) fn merge_brief_row(
    connection: &Connection,
    scope_key: &str,
    goal: &str,
    now: i64,
) -> Result<()> {
    connection.execute(
        "INSERT INTO briefs(scope, goal, updated_at)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(scope) DO UPDATE SET
            goal = excluded.goal,
            updated_at = excluded.updated_at",
        params![scope_key, goal, now],
    )?;
    insert_brief_goal_chunks(connection, scope_key, goal)
}

pub(super) fn push_brief_section_values<S: AsRef<str>>(
    output: &mut String,
    heading: &str,
    values: &[S],
    max_bytes: usize,
) {
    let mut first = true;
    for value in values {
        if first {
            push_bounded(output, heading, max_bytes);
            first = false;
        }
        push_bounded(output, "- ", max_bytes);
        push_bounded(output, value.as_ref(), max_bytes);
        push_bounded(output, "\n", max_bytes);
        if output.len() >= max_bytes {
            break;
        }
    }
}

pub(super) fn utf8_prefix(bytes: &[u8]) -> Result<&str> {
    match std::str::from_utf8(bytes) {
        Ok(text) => Ok(text),
        Err(error) if error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()])
                .map_err(|_| invalid("invalid UTF-8 in brief item"))
        }
        Err(_) => Err(invalid("invalid UTF-8 in brief item")),
    }
}

pub(super) fn push_bounded_prefix(
    output: &mut String,
    text: &str,
    max_bytes: usize,
    truncated: bool,
) {
    let remaining = max_bytes.saturating_sub(output.len());
    if text.len() <= remaining {
        output.push_str(text);
    } else {
        let mut end = remaining;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        output.push_str(&text[..end]);
    }
    if truncated && output.len() < max_bytes && !output.ends_with('\n') {
        output.push('\n');
    }
}

pub(super) fn push_streamed_brief_section(
    connection: &Connection,
    scope_key: &str,
    kind: &str,
    output: &mut String,
    heading: &str,
    max_bytes: usize,
) -> Result<()> {
    let mut statement = connection.prepare_cached(
        "SELECT rowid FROM brief_items
         WHERE scope = ?1 AND kind = ?2 ORDER BY item_index",
    )?;
    let mut rows = statement.query(params![scope_key, kind])?;
    let mut first = true;
    while let Some(row) = rows.next()? {
        let rowid = row.get::<_, i64>(0)?;
        if first {
            push_bounded(output, heading, max_bytes);
            first = false;
        }
        push_bounded(output, "- ", max_bytes);
        let remaining = max_bytes.saturating_sub(output.len());
        if remaining > 0 {
            let blob = connection.blob_open("main", "brief_items", "value", rowid, true)?;
            let bytes_to_read = remaining.min(blob.len());
            let truncated = blob.len() > bytes_to_read;
            let mut bytes = vec![0_u8; bytes_to_read];
            blob.read_at_exact(&mut bytes, 0)?;
            let value = utf8_prefix(&bytes)?;
            push_bounded_prefix(output, value, max_bytes, truncated);
        }
        push_bounded(output, "\n", max_bytes);
        if output.len() >= max_bytes {
            break;
        }
    }
    Ok(())
}

pub(super) fn push_stored_brief_section(
    connection: &Connection,
    scope_key: &str,
    kind: &str,
    output: &mut String,
    heading: &str,
    max_bytes: usize,
) -> Result<()> {
    let mut statement = connection.prepare_cached(
        "SELECT value_preview FROM brief_item_previews
         WHERE scope = ?1 AND kind = ?2 ORDER BY item_index",
    )?;
    let mut rows = statement.query(params![scope_key, kind])?;
    let mut first = true;
    while let Some(row) = rows.next()? {
        let value = row.get_ref(0)?.as_str()?;
        if first {
            push_bounded(output, heading, max_bytes);
            first = false;
        }
        push_bounded(output, "- ", max_bytes);
        push_bounded(output, value, max_bytes);
        push_bounded(output, "\n", max_bytes);
        if output.len() >= max_bytes {
            break;
        }
    }
    Ok(())
}

pub(super) fn merged_brief_preamble_preview(
    connection: &Connection,
    scope_key: &str,
    goal: &str,
    constraints: Option<&[String]>,
    verification_commands: Option<&[String]>,
) -> Result<String> {
    let mut output = String::new();
    let max_bytes = BRIEF_PREAMBLE_PREVIEW_BYTES;
    push_bounded(&mut output, "Goal: ", max_bytes);
    push_bounded(&mut output, goal, max_bytes);
    push_bounded(&mut output, "\n", max_bytes);
    if let Some(constraints) = constraints {
        push_brief_section_values(&mut output, "Constraints:\n", constraints, max_bytes);
    } else {
        push_stored_brief_section(
            connection,
            scope_key,
            "constraint",
            &mut output,
            "Constraints:\n",
            max_bytes,
        )?;
    }
    if let Some(verification_commands) = verification_commands {
        push_brief_section_values(
            &mut output,
            "Verification commands:\n",
            verification_commands,
            max_bytes,
        );
    } else {
        push_stored_brief_section(
            connection,
            scope_key,
            "verification",
            &mut output,
            "Verification commands:\n",
            max_bytes,
        )?;
    }
    Ok(output)
}

pub(super) fn brief_preamble_preview<S: AsRef<str>>(
    goal: &str,
    constraints: &[S],
    verification_commands: &[S],
) -> String {
    let mut output = String::new();
    push_brief_preamble(
        &mut output,
        goal,
        constraints,
        verification_commands,
        BRIEF_PREAMBLE_PREVIEW_BYTES,
    );
    output
}

pub(super) fn push_brief_preamble<S: AsRef<str>>(
    output: &mut String,
    goal: &str,
    constraints: &[S],
    verification_commands: &[S],
    max_bytes: usize,
) {
    push_bounded(output, "Goal: ", max_bytes);
    push_bounded(output, goal, max_bytes);
    push_bounded(output, "\n", max_bytes);
    if !constraints.is_empty() {
        push_bounded(output, "Constraints:\n", max_bytes);
        for constraint in constraints {
            push_bounded(output, "- ", max_bytes);
            push_bounded(output, constraint.as_ref(), max_bytes);
            push_bounded(output, "\n", max_bytes);
        }
    }
    if !verification_commands.is_empty() {
        push_bounded(output, "Verification commands:\n", max_bytes);
        for command in verification_commands {
            push_bounded(output, "- ", max_bytes);
            push_bounded(output, command.as_ref(), max_bytes);
            push_bounded(output, "\n", max_bytes);
        }
    }
}

pub(super) fn collect_ownership_overlaps_in(
    connection: &Connection,
    scope: ContextScope,
    requested_globs: &[String],
    exclude_worker: Option<&WorkerId>,
) -> Result<Vec<OwnershipOverlap>> {
    let mut overlaps = fold_ownership_overlaps_in(
        connection,
        scope,
        requested_globs,
        exclude_worker,
        Vec::new(),
        |mut overlaps, overlap| {
            overlaps.push(overlap);
            overlaps
        },
    )?;
    overlaps.sort_by(|first, second| {
        (&first.worker.0, &first.owned_glob, &first.requested_glob).cmp(&(
            &second.worker.0,
            &second.owned_glob,
            &second.requested_glob,
        ))
    });
    Ok(overlaps)
}

pub(super) fn shared_literal_filter_prefix(prefixes: &[&str]) -> String {
    let Some(first) = prefixes.first() else {
        return String::new();
    };
    let mut shared = (*first).to_owned();
    for prefix in prefixes.iter().skip(1) {
        let mut shared_len = shared
            .bytes()
            .zip(prefix.bytes())
            .take_while(|(first, second)| first == second)
            .count();
        while !shared.is_char_boundary(shared_len) {
            shared_len -= 1;
        }
        shared.truncate(shared_len);
    }
    if prefixes.len() > 1 && prefixes.iter().any(|prefix| *prefix != *first) {
        if let Some(last_separator) = shared.rfind('/') {
            shared.truncate(last_separator);
        } else {
            shared.clear();
        }
    }
    shared
}

pub(super) fn fold_ownership_overlaps_in<T>(
    connection: &Connection,
    scope: ContextScope,
    requested_globs: &[String],
    exclude_worker: Option<&WorkerId>,
    init: T,
    mut fold: impl FnMut(T, OwnershipOverlap) -> T,
) -> Result<T> {
    let scope_key = scope.storage_key();
    let mut unique_requested = Vec::with_capacity(requested_globs.len());
    let mut seen_requested = std::collections::HashSet::new();
    for requested_glob in requested_globs {
        if requested_glob.trim().is_empty() {
            return Err(invalid("ownership glob cannot be empty"));
        }
        if seen_requested.insert(requested_glob.as_str()) {
            unique_requested.push(requested_glob);
        }
    }
    let _read_snapshot = ReadSnapshot::begin(connection)?;
    let mut candidates = connection.prepare_cached(
        "SELECT worker, glob_index, literal_prefix
         FROM (
            SELECT worker, glob_index, literal_prefix
            FROM ownership_glob_index
            WHERE scope = ?1 AND ?2 <> '' AND root_component = ?2
            UNION ALL
            SELECT worker, glob_index, literal_prefix
            FROM ownership_glob_index
            WHERE scope = ?1 AND ?2 <> '' AND root_component = ''
            UNION ALL
            SELECT worker, glob_index, literal_prefix
            FROM ownership_glob_index
            WHERE scope = ?1 AND ?2 = ''
         ) candidates
         WHERE ?3 = ''
            OR candidates.literal_prefix = ''
            OR candidates.literal_prefix = ?3
            OR substr(?3, 1, length(candidates.literal_prefix) + 1) = candidates.literal_prefix || '/'
            OR substr(candidates.literal_prefix, 1, length(?3) + 1) = ?3 || '/'
",
    )?;
    let mut label_statement = connection.prepare_cached(
        "SELECT worker, worker_label
         FROM ownership
         WHERE scope = ?1",
    )?;
    let mut label_rows = label_statement.query(params![scope_key])?;
    let mut labels = std::collections::HashMap::new();
    while let Some(row) = label_rows.next()? {
        labels.insert(row.get::<_, String>(0)?, row.get::<_, String>(1)?);
    }
    drop(label_rows);
    let mut glob_value_statement = connection.prepare_cached(
        "SELECT owned_glob
         FROM ownership_glob_values
         WHERE scope = ?1 AND worker = ?2 AND glob_index = ?3",
    )?;
    let mut grouped = std::collections::BTreeMap::<String, Vec<(&String, String)>>::new();
    for requested_glob in unique_requested {
        let requested_prefix = ownership_literal_prefix(requested_glob);
        let requested_root = ownership_root_component(&requested_prefix).to_owned();
        grouped
            .entry(requested_root)
            .or_default()
            .push((requested_glob, requested_prefix));
    }
    let mut acc = init;
    for (requested_root, requested) in grouped {
        let prefixes = requested
            .iter()
            .map(|(_, prefix)| prefix.as_str())
            .collect::<Vec<_>>();
        let filter_prefix = shared_literal_filter_prefix(&prefixes);
        let mut sorted_requested = (0..requested.len()).collect::<Vec<_>>();
        sorted_requested.sort_by(|first, second| requested[*first].1.cmp(&requested[*second].1));
        let mut exact_prefixes = std::collections::HashMap::<&str, Vec<usize>>::new();
        for (position, (_, requested_prefix)) in requested.iter().enumerate() {
            exact_prefixes
                .entry(requested_prefix.as_str())
                .or_default()
                .push(position);
        }
        let mut rows = candidates.query(params![scope_key, requested_root, filter_prefix])?;
        let mut matched_requested = Vec::new();
        while let Some(row) = rows.next()? {
            let worker = row.get::<_, String>(0)?;
            if exclude_worker.is_some_and(|excluded| excluded.to_string() == worker) {
                continue;
            }
            let glob_index = row.get::<_, i64>(1)? as usize;
            let owned_prefix = row.get::<_, String>(2)?;
            matched_requested.clear();
            if owned_prefix.is_empty() {
                matched_requested.extend(0..requested.len());
            } else {
                if let Some(positions) = exact_prefixes.get("") {
                    matched_requested.extend(positions.iter().copied());
                }
                for (index, character) in owned_prefix.char_indices() {
                    if character == '/'
                        && let Some(positions) = exact_prefixes.get(&owned_prefix[..index])
                    {
                        matched_requested.extend(positions.iter().copied());
                    }
                }
                if let Some(positions) = exact_prefixes.get(owned_prefix.as_str()) {
                    matched_requested.extend(positions.iter().copied());
                }
                let descendant_prefix = format!("{owned_prefix}/");
                let first = sorted_requested.partition_point(|position| {
                    requested[*position].1.as_str() < descendant_prefix.as_str()
                });
                for position in sorted_requested[first..].iter().copied() {
                    let requested_prefix = requested[position].1.as_str();
                    if !requested_prefix.starts_with(&descendant_prefix) {
                        break;
                    }
                    matched_requested.push(position);
                }
            }
            if matched_requested.is_empty() {
                continue;
            }
            matched_requested.sort_unstable();
            matched_requested.dedup();
            let Some(label) = labels.get(&worker) else {
                continue;
            };
            let Some(owned_glob) = glob_value_statement
                .query_row(params![scope_key, worker, glob_index as i64], |row| {
                    row.get::<_, String>(0)
                })
                .optional()?
            else {
                continue;
            };
            for position in matched_requested.iter().copied() {
                acc = fold(
                    acc,
                    OwnershipOverlap {
                        worker: parse_worker_id(worker.clone())?,
                        label: WorkerLabel::new(label.clone()),
                        owned_glob: owned_glob.clone(),
                        requested_glob: requested[position].0.clone(),
                    },
                );
            }
        }
    }
    Ok(acc)
}

pub fn canonicalize_worktree_path(path: &Path) -> PathBuf {
    dunce::canonicalize(path).unwrap_or_else(|_| normalize_path_components(dunce::simplified(path)))
}

pub(super) fn canonicalize_changed_path(path: &Path) -> PathBuf {
    if let Ok(canonical) = dunce::canonicalize(path) {
        return canonical;
    }
    if let (Some(parent), Some(file_name)) = (path.parent(), path.file_name())
        && let Ok(canonical_parent) = dunce::canonicalize(parent)
    {
        return canonical_parent.join(file_name);
    }
    normalize_path_components(dunce::simplified(path))
}

pub fn normalize_path_components(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            component => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

pub(super) fn normalized_changed_file(path: &Path) -> Result<String> {
    let mut components = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::Prefix(prefix) => components.push(
                prefix
                    .as_os_str()
                    .to_str()
                    .ok_or_else(|| invalid("changed file path must be valid UTF-8"))?
                    .to_owned(),
            ),
            std::path::Component::RootDir => components.push(String::new()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => components.push("..".to_owned()),
            std::path::Component::Normal(part) => components.push(
                part.to_str()
                    .ok_or_else(|| invalid("changed file path must be valid UTF-8"))?
                    .to_owned(),
            ),
        }
    }
    let normalized = components.join("/");
    if normalized.trim().is_empty() {
        return Err(invalid("changed file path cannot be empty"));
    }
    Ok(normalized)
}

pub(super) fn normalized_glob_pattern(glob: &str) -> std::borrow::Cow<'_, str> {
    if !glob.split('/').any(|component| component == ".") {
        return std::borrow::Cow::Borrowed(glob);
    }
    std::borrow::Cow::Owned(
        glob.split('/')
            .filter(|component| *component != ".")
            .collect::<Vec<_>>()
            .join("/"),
    )
}

pub(super) fn longest_required_glob_literal(glob: &str) -> Option<&str> {
    let mut runs = Vec::new();
    let mut run_start = None;
    let mut brace_depth = 0usize;
    let mut escaped = false;
    for (index, character) in glob.char_indices() {
        if escaped {
            escaped = false;
            if let Some(start) = run_start.take() {
                runs.push((start, index));
            }
            continue;
        }
        if brace_depth > 0 {
            if character == '{' {
                brace_depth += 1;
            } else if character == '}' {
                brace_depth -= 1;
            }
            if let Some(start) = run_start.take() {
                runs.push((start, index));
            }
            continue;
        }
        match character {
            '\\' => {
                escaped = true;
                if let Some(start) = run_start.take() {
                    runs.push((start, index));
                }
            }
            '*' | '?' | '/' => {
                if let Some(start) = run_start.take() {
                    runs.push((start, index));
                }
            }
            '[' => {
                if let Some(start) = run_start.take() {
                    runs.push((start, index));
                }
                break;
            }
            '{' => {
                brace_depth = 1;
                if let Some(start) = run_start.take() {
                    runs.push((start, index));
                }
            }
            _ => {
                if run_start.is_none() {
                    run_start = Some(index);
                }
            }
        }
    }
    if let Some(start) = run_start.take() {
        runs.push((start, glob.len()));
    }
    runs.into_iter()
        .max_by_key(|(start, end)| end - start)
        .map(|(start, end)| &glob[start..end])
        .filter(|literal| !literal.is_empty())
        .map(|literal| {
            if literal.len() <= 128 {
                literal
            } else {
                let mut end = 128;
                while !literal.is_char_boundary(end) {
                    end -= 1;
                }
                &literal[..end]
            }
        })
}

pub(super) fn collect_ownership_edit_overlaps_in(
    connection: &Connection,
    scope: ContextScope,
    changed_files: &[PathBuf],
    worktree_root: Option<&Path>,
    exclude_worker: Option<&WorkerId>,
) -> Result<Vec<OwnershipEditOverlap>> {
    let mut overlaps = fold_ownership_edit_overlaps_in(
        connection,
        scope,
        changed_files,
        worktree_root,
        exclude_worker,
        Vec::new(),
        |mut overlaps, overlap| {
            overlaps.push(overlap);
            overlaps
        },
    )?;
    overlaps.sort_by(|first, second| {
        (&first.worker.0, &first.owned_glob, &first.changed_file).cmp(&(
            &second.worker.0,
            &second.owned_glob,
            &second.changed_file,
        ))
    });
    Ok(overlaps)
}

type NormalizedChangedFile = (
    usize,
    String,
    Vec<String>,
    Vec<String>,
    Vec<PathBuf>,
    Vec<String>,
);

struct OwnershipEditCandidate {
    worker: String,
    glob_index: usize,
    owned_prefix: String,
    label: String,
}

pub(super) fn fold_ownership_edit_overlaps_in<T>(
    connection: &Connection,
    scope: ContextScope,
    changed_files: &[PathBuf],
    worktree_root: Option<&Path>,
    exclude_worker: Option<&WorkerId>,
    init: T,
    mut fold: impl FnMut(T, OwnershipEditOverlap) -> T,
) -> Result<T> {
    let scope_key = scope.storage_key();
    let worktree_root = worktree_root.map(canonicalize_worktree_path);
    let mut normalized_files = Vec::with_capacity(changed_files.len());
    let mut seen_files = std::collections::HashSet::new();
    for (index, changed_path) in changed_files.iter().enumerate() {
        let changed_file = normalized_changed_file(changed_path)?;
        let match_paths = if changed_path.is_absolute() {
            let canonical = canonicalize_changed_path(changed_path);
            let lexical = normalize_path_components(dunce::simplified(changed_path));
            let mut paths = vec![canonical];
            if lexical != paths[0] {
                paths.push(lexical);
            }
            paths
        } else {
            vec![changed_path.clone()]
        };
        let mut project_relatives = Vec::new();
        if changed_path.is_absolute()
            && let Some(root) = worktree_root.as_ref()
        {
            for match_path in &match_paths {
                if let Ok(relative) = match_path.strip_prefix(root)
                    && let Ok(relative) = normalized_changed_file(relative)
                    && !project_relatives.contains(&relative)
                {
                    project_relatives.push(relative);
                }
            }
        }
        let scan_files = if changed_path.is_absolute() {
            if project_relatives.is_empty() {
                vec![String::new()]
            } else {
                project_relatives.clone()
            }
        } else {
            vec![changed_file.clone()]
        };
        let absolute_paths = if changed_path.is_absolute() {
            match_paths
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        if seen_files.insert((changed_file.clone(), changed_path.is_absolute())) {
            normalized_files.push((
                index,
                changed_file,
                scan_files,
                project_relatives,
                match_paths,
                absolute_paths,
            ));
        }
    }
    normalized_files.sort_by(|(_, first, _, _, _, _), (_, second, _, _, _, _)| first.cmp(second));
    let mut candidates = connection.prepare_cached(
        "SELECT candidates.worker, candidates.glob_index, candidates.literal_prefix,
                glob_values.owned_glob, candidates.worktree_path, ownership.worker_label
         FROM (
            SELECT worker, glob_index, literal_prefix, required_literal, worktree_path
            FROM ownership_glob_index
            WHERE scope = ?1 AND ?2 <> '' AND root_component = ?2
            UNION
            SELECT worker, glob_index, literal_prefix, required_literal, worktree_path
            FROM ownership_glob_index
            WHERE scope = ?1 AND ?2 <> '' AND root_component = ''
            UNION
            SELECT worker, glob_index, literal_prefix, required_literal, worktree_path
            FROM ownership_glob_index
            WHERE scope = ?1 AND ?2 = ''
            UNION
            SELECT worker, glob_index, literal_prefix, required_literal, worktree_path
            FROM ownership_glob_index
            WHERE scope = ?1 AND (?4 <> '' OR ?5 <> '') AND worktree_path <> '' AND (
                worktree_path = ?4
                OR substr(?4, 1, length(worktree_path) + 1) = worktree_path || '/'
                OR substr(?4, 1, length(worktree_path) + 1) = worktree_path || char(92)
                OR worktree_path = ?5
                OR substr(?5, 1, length(worktree_path) + 1) = worktree_path || '/'
                OR substr(?5, 1, length(worktree_path) + 1) = worktree_path || char(92)
            )
         ) candidates
         JOIN ownership ON ownership.scope = ?1 AND ownership.worker = candidates.worker
         JOIN ownership_glob_values glob_values
            ON glob_values.scope = ?1
            AND glob_values.worker = candidates.worker
            AND glob_values.glob_index = candidates.glob_index
         WHERE (?6 = ''
            OR candidates.required_literal = ''
            OR instr(?6, candidates.required_literal) > 0
            OR (?4 <> '' AND instr(?4, candidates.required_literal) > 0)
            OR (?5 <> '' AND instr(?5, candidates.required_literal) > 0))
           AND (
            ?3 = ''
            OR candidates.literal_prefix = ''
            OR candidates.literal_prefix = ?3
            OR substr(?3, 1, length(candidates.literal_prefix) + 1) = candidates.literal_prefix || '/'
            OR substr(candidates.literal_prefix, 1, length(?3) + 1) = ?3 || '/'
            OR ((?4 <> '' OR ?5 <> '') AND candidates.worktree_path <> '' AND (
                candidates.worktree_path = ?4
                OR substr(?4, 1, length(candidates.worktree_path) + 1) = candidates.worktree_path || '/'
                OR substr(?4, 1, length(candidates.worktree_path) + 1) = candidates.worktree_path || char(92)
                OR candidates.worktree_path = ?5
                OR substr(?5, 1, length(candidates.worktree_path) + 1) = candidates.worktree_path || '/'
                OR substr(?5, 1, length(candidates.worktree_path) + 1) = candidates.worktree_path || char(92)
            ))
           )
         ORDER BY candidates.worker, candidates.glob_index",
    )?;
    let mut matcher_cache: std::collections::HashMap<Arc<str>, Arc<globset::GlobMatcher>> =
        std::collections::HashMap::new();
    let mut batch_roots = std::collections::HashSet::new();
    for (_, _, scan_files, _, _, _) in &normalized_files {
        if scan_files.len() == 1 {
            let changed_prefix = ownership_literal_prefix(&scan_files[0]);
            batch_roots.insert(ownership_root_component(&changed_prefix).to_owned());
        }
    }
    let can_batch_relative = normalized_files.len() > 1
        && batch_roots.len() < normalized_files.len()
        && normalized_files
            .iter()
            .all(|(_, _, scan_files, _, _, absolute_paths)| {
                scan_files.len() == 1 && absolute_paths.is_empty()
            });
    if can_batch_relative {
        return fold_batched_relative_ownership_edit_overlaps(
            connection,
            &scope_key,
            &normalized_files,
            exclude_worker,
            init,
            fold,
        );
    }
    let mut acc = init;
    for (index, changed_file, scan_files, project_relatives, match_paths, absolute_paths) in
        normalized_files
    {
        let changed_path = &changed_files[index];
        let first_absolute = absolute_paths.first().map(String::as_str).unwrap_or("");
        let second_absolute = absolute_paths.get(1).map(String::as_str).unwrap_or("");
        let mut seen_candidates = std::collections::HashSet::new();
        for scan_file in scan_files {
            let changed_prefix = if scan_file.is_empty() {
                String::new()
            } else {
                ownership_literal_prefix(&scan_file)
            };
            let changed_root = ownership_root_component(&changed_prefix);
            let mut rows = candidates.query(params![
                scope_key,
                changed_root,
                changed_prefix,
                first_absolute,
                second_absolute,
                scan_file
            ])?;
            while let Some(row) = rows.next()? {
                let worker = row.get::<_, String>(0)?;
                let glob_index = row.get::<_, i64>(1)? as usize;
                if exclude_worker.is_some_and(|excluded| excluded.to_string() == worker) {
                    continue;
                }
                let owned_prefix = row.get::<_, String>(2)?;
                let owned_glob = row.get::<_, String>(3)?;
                let worktree_path = row.get::<_, Option<String>>(4)?;
                let label = row.get::<_, String>(5)?;
                let worker_id = parse_worker_id(worker.clone())?;
                let normalized_glob = normalized_glob_pattern(&owned_glob);
                let exact_glob = !normalized_glob
                    .chars()
                    .any(|character| matches!(character, '*' | '?' | '[' | ']' | '{' | '}' | '\\'));
                let required_literal = longest_required_glob_literal(&normalized_glob);
                let mut worktree_relatives = Vec::new();
                if changed_path.is_absolute()
                    && let Some(worktree) = worktree_path.as_deref()
                {
                    for match_path in &match_paths {
                        if let Ok(relative) = match_path.strip_prefix(worktree)
                            && let Ok(relative) = normalized_changed_file(relative)
                            && !worktree_relatives.contains(&relative)
                        {
                            worktree_relatives.push(relative);
                        }
                    }
                }
                if !literal_prefixes_overlap(&changed_prefix, &owned_prefix)
                    && worktree_relatives.is_empty()
                {
                    continue;
                }
                if !seen_candidates.insert((worker.clone(), glob_index)) {
                    continue;
                }
                let contains_required_literal = |candidate: &str| {
                    required_literal.is_none_or(|literal| candidate.contains(literal))
                };
                if !contains_required_literal(&changed_file)
                    && !worktree_relatives
                        .iter()
                        .any(|relative| contains_required_literal(relative))
                    && !project_relatives
                        .iter()
                        .any(|relative| contains_required_literal(relative))
                {
                    continue;
                }
                let matcher = if exact_glob {
                    None
                } else if let Some(matcher) = matcher_cache.get(normalized_glob.as_ref()) {
                    Some(matcher.clone())
                } else {
                    let Some(matcher) = globset::Glob::new(normalized_glob.as_ref())
                        .map(|glob| Arc::new(glob.compile_matcher()))
                        .ok()
                    else {
                        continue;
                    };
                    if matcher_cache.len() < 16 {
                        matcher_cache.insert(Arc::from(normalized_glob.as_ref()), matcher.clone());
                    }
                    Some(matcher)
                };
                let glob_matches = |candidate: &str| match &matcher {
                    Some(matcher) => matcher.is_match(candidate),
                    None => candidate == normalized_glob.as_ref(),
                };
                let matches_worktree_relative = worktree_relatives
                    .iter()
                    .any(|relative| glob_matches(relative));
                let matches_project_relative = project_relatives
                    .iter()
                    .any(|relative| glob_matches(relative));
                if !glob_matches(&changed_file)
                    && !matches_worktree_relative
                    && !matches_project_relative
                {
                    continue;
                }
                acc = fold(
                    acc,
                    OwnershipEditOverlap {
                        worker: worker_id,
                        label: WorkerLabel::new(label),
                        owned_glob,
                        changed_file: changed_file.clone(),
                    },
                );
            }
        }
    }
    Ok(acc)
}

pub(super) const SCAN_NGRAM_LEN: usize = 16;
pub(super) const SCAN_NGRAM_BITS: usize = 1 << 22;

pub(super) fn scan_ngram_positions(bytes: &[u8]) -> [usize; 4] {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash ^= hash >> 32;
    hash = hash.wrapping_mul(0xd6e8feb86659fd93);
    hash ^= hash >> 32;
    let first = hash;
    let second = hash.rotate_left(32) | 1;
    let mut positions = [0usize; 4];
    for (index, position) in positions.iter_mut().enumerate() {
        *position =
            first.wrapping_add(second.wrapping_mul(index as u64)) as usize & (SCAN_NGRAM_BITS - 1);
    }
    positions
}

pub(super) fn insert_scan_ngram(bitset: &mut [u64], bytes: &[u8]) {
    for position in scan_ngram_positions(bytes) {
        bitset[position / 64] |= 1u64 << (position % 64);
    }
}

pub(super) fn scan_ngrams_contain(bitset: &[u64], bytes: &[u8]) -> bool {
    scan_ngram_positions(bytes)
        .iter()
        .all(|position| bitset[position / 64] & (1u64 << (position % 64)) != 0)
}

struct ReadSnapshot<'a> {
    connection: &'a Connection,
    active: bool,
}

impl<'a> ReadSnapshot<'a> {
    fn begin(connection: &'a Connection) -> Result<Self> {
        if connection.is_autocommit() {
            connection.execute_batch("BEGIN DEFERRED")?;
            return Ok(Self {
                connection,
                active: true,
            });
        }
        Ok(Self {
            connection,
            active: false,
        })
    }
}

impl Drop for ReadSnapshot<'_> {
    fn drop(&mut self) {
        if self.active {
            let _ = self.connection.execute_batch("ROLLBACK");
        }
    }
}

pub(super) fn fold_batched_relative_ownership_edit_overlaps<T>(
    connection: &Connection,
    scope_key: &str,
    normalized_files: &[NormalizedChangedFile],
    exclude_worker: Option<&WorkerId>,
    init: T,
    mut fold: impl FnMut(T, OwnershipEditOverlap) -> T,
) -> Result<T> {
    let _read_snapshot = ReadSnapshot::begin(connection)?;
    let mut grouped = std::collections::BTreeMap::<String, Vec<usize>>::new();
    for (position, (_, _, scan_files, _, _, _)) in normalized_files.iter().enumerate() {
        let scan_file = &scan_files[0];
        let changed_prefix = ownership_literal_prefix(scan_file);
        let changed_root = ownership_root_component(&changed_prefix).to_owned();
        grouped.entry(changed_root).or_default().push(position);
    }

    let mut metadata_statement = connection.prepare_cached(
        "SELECT candidates.worker, candidates.glob_index, candidates.literal_prefix,
                candidates.required_literal
         FROM (
            SELECT worker, glob_index, literal_prefix, required_literal
            FROM ownership_glob_index
            WHERE scope = ?1 AND ?2 <> '' AND root_component = ?2
            UNION
            SELECT worker, glob_index, literal_prefix, required_literal
            FROM ownership_glob_index
            WHERE scope = ?1 AND ?2 <> '' AND root_component = ''
            UNION
            SELECT worker, glob_index, literal_prefix, required_literal
            FROM ownership_glob_index
            WHERE scope = ?1 AND ?2 = ''
         ) candidates
         WHERE (
            ?3 = ''
            OR candidates.literal_prefix = ''
            OR candidates.literal_prefix = ?3
            OR substr(?3, 1, length(candidates.literal_prefix) + 1) = candidates.literal_prefix || '/'
            OR substr(candidates.literal_prefix, 1, length(?3) + 1) = ?3 || '/'
           )
         ORDER BY candidates.worker, candidates.glob_index",
    )?;
    let mut label_statement = connection.prepare_cached(
        "SELECT worker, worker_label
         FROM ownership
         WHERE scope = ?1",
    )?;
    let mut label_rows = label_statement.query(params![scope_key])?;
    let mut labels = std::collections::HashMap::new();
    while let Some(row) = label_rows.next()? {
        labels.insert(row.get::<_, String>(0)?, row.get::<_, String>(1)?);
    }
    drop(label_rows);
    let mut glob_value_statement = connection.prepare_cached(
        "SELECT owned_glob
         FROM ownership_glob_values
         WHERE scope = ?1 AND worker = ?2 AND glob_index = ?3",
    )?;
    let mut matcher_cache: std::collections::HashMap<Arc<str>, Arc<globset::GlobMatcher>> =
        std::collections::HashMap::new();
    let mut acc = init;

    for (changed_root, positions) in grouped {
        let prefixes = positions
            .iter()
            .map(|position| ownership_literal_prefix(&normalized_files[*position].2[0]))
            .collect::<Vec<_>>();
        let prefix_refs = prefixes.iter().map(String::as_str).collect::<Vec<_>>();
        let filter_prefix = shared_literal_filter_prefix(&prefix_refs);
        let scan_files = positions
            .iter()
            .map(|position| normalized_files[*position].2[0].as_str())
            .collect::<Vec<_>>();
        // Probabilistic prefilter only: exact substring and glob checks below decide correctness.
        let mut scan_ngrams = vec![0u64; SCAN_NGRAM_BITS / 64];
        for scan_file in &scan_files {
            let bytes = scan_file.as_bytes();
            if bytes.len() >= SCAN_NGRAM_LEN {
                for window in bytes.windows(SCAN_NGRAM_LEN) {
                    insert_scan_ngram(&mut scan_ngrams, window);
                }
            }
        }
        let mut rows = metadata_statement.query(params![scope_key, changed_root, filter_prefix])?;
        let mut candidates = Vec::new();
        while let Some(row) = rows.next()? {
            let worker = row.get::<_, String>(0)?;
            if exclude_worker.is_some_and(|excluded| excluded.to_string() == worker) {
                continue;
            }
            let required_literal = row.get::<_, String>(3)?;
            let literal_matches_scan = required_literal.is_empty()
                || if required_literal.len() >= SCAN_NGRAM_LEN {
                    scan_ngrams_contain(
                        &scan_ngrams,
                        &required_literal.as_bytes()[..SCAN_NGRAM_LEN],
                    )
                } else {
                    scan_files
                        .iter()
                        .any(|scan_file| scan_file.contains(required_literal.as_str()))
                };
            if !literal_matches_scan {
                continue;
            }
            let Some(label) = labels.get(&worker) else {
                continue;
            };
            candidates.push(OwnershipEditCandidate {
                worker,
                glob_index: row.get::<_, i64>(1)? as usize,
                owned_prefix: row.get(2)?,
                label: label.clone(),
            });
        }
        drop(rows);
        if candidates.is_empty() {
            continue;
        }

        for candidate in &candidates {
            let Some(owned_glob) = glob_value_statement
                .query_row(
                    params![scope_key, candidate.worker, candidate.glob_index as i64],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
            else {
                continue;
            };
            let normalized_glob = normalized_glob_pattern(&owned_glob);
            let exact_glob = !normalized_glob
                .chars()
                .any(|character| matches!(character, '*' | '?' | '[' | ']' | '{' | '}' | '\\'));
            let required_literal = longest_required_glob_literal(&normalized_glob);
            let mut matcher = None;
            let mut matcher_checked = false;
            for position in positions.iter().copied() {
                let (_, changed_file, scan_files, _, _, _) = &normalized_files[position];
                let scan_file = &scan_files[0];
                let changed_prefix = ownership_literal_prefix(scan_file);
                if !literal_prefixes_overlap(&changed_prefix, &candidate.owned_prefix) {
                    continue;
                }
                if required_literal.is_some_and(|literal| !changed_file.contains(literal)) {
                    continue;
                }
                if !exact_glob && !matcher_checked {
                    matcher_checked = true;
                    matcher = if let Some(matcher) = matcher_cache.get(normalized_glob.as_ref()) {
                        Some(matcher.clone())
                    } else {
                        let Some(matcher) = globset::Glob::new(normalized_glob.as_ref())
                            .map(|glob| Arc::new(glob.compile_matcher()))
                            .ok()
                        else {
                            continue;
                        };
                        if matcher_cache.len() < 16 {
                            matcher_cache
                                .insert(Arc::from(normalized_glob.as_ref()), matcher.clone());
                        }
                        Some(matcher)
                    };
                }
                let matches = if exact_glob {
                    changed_file.as_str() == normalized_glob.as_ref()
                } else {
                    matcher
                        .as_ref()
                        .is_some_and(|matcher| matcher.is_match(changed_file))
                };
                if !matches {
                    continue;
                }
                acc = fold(
                    acc,
                    OwnershipEditOverlap {
                        worker: parse_worker_id(candidate.worker.clone())?,
                        label: WorkerLabel::new(candidate.label.clone()),
                        owned_glob: owned_glob.clone(),
                        changed_file: changed_file.clone(),
                    },
                );
            }
        }
    }
    Ok(acc)
}

pub(super) fn cap_utf8(value: &str, max_bytes: usize) -> &str {
    if value.len() <= max_bytes {
        return value;
    }
    let mut end = max_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

pub(super) fn ownership_literal_prefix(glob: &str) -> String {
    let normalized = glob.strip_prefix("./").unwrap_or(glob);
    let mut components = Vec::new();
    for component in normalized.split('/') {
        if component.is_empty()
            || component
                .chars()
                .any(|character| matches!(character, '*' | '?' | '[' | ']' | '{' | '}'))
        {
            break;
        }
        if component != "." {
            components.push(component);
        }
    }
    cap_utf8(&components.join("/"), 256).to_owned()
}

pub(super) fn ownership_root_component(literal_prefix: &str) -> &str {
    literal_prefix.split('/').next().unwrap_or("")
}

pub(super) fn literal_prefixes_overlap(first: &str, second: &str) -> bool {
    first.is_empty()
        || second.is_empty()
        || first == second
        || first
            .strip_prefix(second)
            .is_some_and(|rest| rest.starts_with('/'))
        || second
            .strip_prefix(first)
            .is_some_and(|rest| rest.starts_with('/'))
}

pub(super) const ENTRY_VALUE_CHUNK_LEN: usize = 64 * 1024;

pub(super) fn entry_value_chunk_end(value: &str, start: usize) -> usize {
    let mut end = (start + ENTRY_VALUE_CHUNK_LEN).min(value.len());
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    if end < value.len() && end > start && value.as_bytes()[end - 1] == b'\r' {
        end -= 1;
    }
    end
}

pub(super) fn insert_entry_value_chunks(
    connection: &Connection,
    scope: &str,
    key: &str,
    entry_version: u64,
    value: &str,
) -> Result<()> {
    if value.len() <= ENTRY_VALUE_CHUNK_LEN {
        return Ok(());
    }
    let mut statement = connection.prepare_cached(
        "INSERT INTO entry_value_chunks(scope, key, chunk_index, entry_version, value_chunk)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    let mut start = 0usize;
    let mut index = 0i64;
    while start < value.len() {
        let end = entry_value_chunk_end(value, start);
        statement.execute(params![
            scope,
            key,
            index,
            entry_version as i64,
            &value[start..end]
        ])?;
        start = end;
        index += 1;
    }
    Ok(())
}

pub(super) fn replace_entry_value_chunks(
    connection: &Connection,
    scope: &str,
    key: &str,
    entry_version: u64,
    value: &str,
) -> Result<()> {
    connection.execute(
        "DELETE FROM entry_value_chunks WHERE scope = ?1 AND key = ?2",
        params![scope, key],
    )?;
    insert_entry_value_chunks(connection, scope, key, entry_version, value)
}

pub(super) fn insert_brief_goal_chunks(
    connection: &Connection,
    scope: &str,
    goal: &str,
) -> Result<()> {
    if goal.len() <= ENTRY_VALUE_CHUNK_LEN {
        return Ok(());
    }
    let mut statement = connection.prepare_cached(
        "INSERT INTO brief_goal_chunks(scope, chunk_index, value_chunk)
         VALUES (?1, ?2, ?3)",
    )?;
    let mut start = 0;
    let mut chunk_index = 0_i64;
    while start < goal.len() {
        let end = entry_value_chunk_end(goal, start);
        statement.execute(params![scope, chunk_index, &goal[start..end]])?;
        start = end;
        chunk_index += 1;
    }
    Ok(())
}

pub(super) fn insert_brief_item_chunks(
    connection: &Connection,
    scope: &str,
    kind: &str,
    item_index: i64,
    value: &str,
) -> Result<()> {
    if value.len() <= ENTRY_VALUE_CHUNK_LEN {
        return Ok(());
    }
    let mut statement = connection.prepare_cached(
        "INSERT INTO brief_item_chunks(scope, kind, item_index, chunk_index, value_chunk)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    let mut start = 0;
    let mut chunk_index = 0_i64;
    while start < value.len() {
        let end = entry_value_chunk_end(value, start);
        statement.execute(params![
            scope,
            kind,
            item_index,
            chunk_index,
            &value[start..end],
        ])?;
        start = end;
        chunk_index += 1;
    }
    Ok(())
}

pub(super) fn insert_handoff_summary_chunks(
    connection: &Connection,
    scope: &str,
    worker: &str,
    summary_revision: u64,
    summary: &str,
) -> Result<()> {
    if summary.len() <= ENTRY_VALUE_CHUNK_LEN {
        return Ok(());
    }
    let mut statement = connection.prepare_cached(
        "INSERT INTO handoff_summary_chunks(
            scope, worker, chunk_index, summary_revision, value_chunk
         ) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    let mut start = 0;
    let mut chunk_index = 0_i64;
    while start < summary.len() {
        let end = entry_value_chunk_end(summary, start);
        statement.execute(params![
            scope,
            worker,
            chunk_index,
            summary_revision as i64,
            &summary[start..end],
        ])?;
        start = end;
        chunk_index += 1;
    }
    Ok(())
}

pub(super) fn replace_handoff_summary_chunks(
    connection: &Connection,
    scope: &str,
    worker: &str,
    summary_revision: u64,
    summary: &str,
) -> Result<()> {
    connection.execute(
        "DELETE FROM handoff_summary_chunks WHERE scope = ?1 AND worker = ?2",
        params![scope, worker],
    )?;
    insert_handoff_summary_chunks(connection, scope, worker, summary_revision, summary)
}

pub(super) fn insert_ownership_index_rows(
    connection: &Connection,
    scope: &str,
    worker: &str,
    worktree_path: &str,
    globs: &[String],
) -> Result<()> {
    let mut statement = connection.prepare_cached(
        "INSERT INTO ownership_glob_index(
            scope, root_component, worker, glob_index, literal_prefix, required_literal, worktree_path
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    let mut values_statement = connection.prepare_cached(
        "INSERT INTO ownership_glob_values(scope, worker, glob_index, owned_glob)
         VALUES (?1, ?2, ?3, ?4)",
    )?;
    for (index, glob) in globs.iter().enumerate() {
        let literal_prefix = ownership_literal_prefix(glob);
        let index = index as i64;
        statement.execute(params![
            scope,
            ownership_root_component(&literal_prefix),
            worker,
            index,
            literal_prefix,
            longest_required_glob_literal(&normalized_glob_pattern(glob)).unwrap_or(""),
            worktree_path,
        ])?;
        values_statement.execute(params![scope, worker, index, glob])?;
    }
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
    let mut inlined = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\r' {
            if characters.peek() == Some(&'\n') {
                characters.next();
            }
            inlined.push(' ');
        } else if character == '\n'
            || character == '\t'
            || character == '\u{2028}'
            || character == '\u{2029}'
        {
            inlined.push(' ');
        } else if character.is_control() {
            inlined.push('\u{fffd}');
        } else {
            inlined.push(character);
        }
    }
    inlined
}

pub(super) fn inline_preview(text: &str) -> String {
    inline_text(&text.chars().take(160).collect::<String>())
}

pub(super) fn handoff_preview(summary: &str) -> String {
    inline_preview(summary)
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
    if output.len() < max_bytes && !output.ends_with('\n') {
        output.push('\n');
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
    use chrono::Utc;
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

    fn ownership_record(label: &'static str, globs: &[&str]) -> OwnershipRecord {
        let (worker, label) = labeled_worker(label);
        OwnershipRecord {
            worker,
            label,
            worktree: PathBuf::from("/tmp/worktree"),
            branch: None,
            globs: globs.iter().map(|glob| shared_text(glob)).collect(),
        }
    }

    #[cfg(windows)]
    #[test]
    fn worktree_paths_use_user_facing_windows_form() {
        let path = canonicalize_worktree_path(Path::new(
            r"\\?\C:\hyperlattice-test-worktree-that-does-not-exist",
        ));
        assert_eq!(
            path,
            PathBuf::from(r"C:\hyperlattice-test-worktree-that-does-not-exist")
        );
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
    fn brief_previews_are_bounded_and_backfilled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("context.sqlite3");
        {
            let connection = rusqlite::Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE briefs (
                        scope TEXT PRIMARY KEY,
                        goal TEXT NOT NULL,
                        constraints_json TEXT NOT NULL,
                        verification_json TEXT NOT NULL,
                        updated_at INTEGER NOT NULL
                    ) STRICT, WITHOUT ROWID;
                    INSERT INTO briefs VALUES (
                        'run:00000000-0000-0000-0000-00000000002a',
                        'legacy goal',
                        '[\"legacy constraint\"]',
                        '[\"cargo test\"]',
                        0
                    );
                    PRAGMA user_version = 4;",
                )
                .unwrap();
        }
        let store = ContextStore::open_database(&path).unwrap();
        let preamble = store.render_preamble(scope(), 4096).unwrap();
        assert!(preamble.contains("Goal: legacy goal"), "{preamble}");
        assert!(preamble.contains("- legacy constraint"), "{preamble}");
        assert!(preamble.contains("- cargo test"), "{preamble}");
        assert_eq!(
            store.brief(scope()).unwrap().unwrap().constraints,
            shared_texts(&["legacy constraint".to_owned()])
        );
        assert!(!table_has_column(&store.connection, "briefs", "constraints_json").unwrap());
        assert!(!table_has_column(&store.connection, "briefs", "verification_json").unwrap());
        for table in ["brief_items", "brief_item_previews"] {
            let rows: i64 = store
                .connection
                .query_row(
                    &format!("SELECT count(*) FROM {table} WHERE scope = ?1"),
                    params![scope().storage_key()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(rows, 2);
        }
    }

    #[test]
    fn brief_previews_are_regenerated_when_the_budget_expands() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("context.sqlite3");
        let constraint = "x".repeat(20000);
        {
            let connection = rusqlite::Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE briefs (
                        scope TEXT PRIMARY KEY,
                        goal TEXT NOT NULL,
                        constraints_json TEXT NOT NULL,
                        verification_json TEXT NOT NULL,
                        preamble_preview TEXT NOT NULL DEFAULT '',
                        updated_at INTEGER NOT NULL
                    ) STRICT, WITHOUT ROWID;
                    PRAGMA user_version = 8;",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO briefs VALUES (?1, 'legacy goal', ?2, '[\"cargo test\"]', 'short preview', 0)",
                    params![
                        scope().storage_key(),
                        serde_json::to_string(&[&constraint]).unwrap()
                    ],
                )
                .unwrap();
        }
        let store = ContextStore::open_database(&path).unwrap();
        let preview_len: i64 = store
            .connection
            .query_row(
                "SELECT length(preamble_preview) FROM briefs WHERE scope = ?1",
                params![scope().storage_key()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(preview_len as usize, BRIEF_PREAMBLE_PREVIEW_BYTES);
        let preamble = store.render_preamble(scope(), 8192).unwrap();
        assert!(preamble.contains(&"x".repeat(5000)), "{preamble}");
    }

    #[test]
    fn shared_literal_filter_prefix_preserves_unicode_boundaries() {
        assert_eq!(
            shared_literal_filter_prefix(&["src/café/**", "src/cafê/**"]),
            "src"
        );
        assert_eq!(
            shared_literal_filter_prefix(&["src/feature"]),
            "src/feature"
        );
        assert_eq!(
            shared_literal_filter_prefix(&["src/feature", "src/feature"]),
            "src/feature"
        );
    }

    #[test]
    fn required_glob_literals_skip_wildcard_alternatives() {
        assert_eq!(
            longest_required_glob_literal("src/*worker-0000xxxxxxxx/**"),
            Some("worker-0000xxxxxxxx")
        );
        assert_eq!(
            longest_required_glob_literal("src/{alpha,beta}/**"),
            Some("src")
        );
        assert_eq!(longest_required_glob_literal("**"), None);
        assert_eq!(
            longest_required_glob_literal("src/[[:digit:]abcdef]*.rs"),
            Some("src")
        );
    }

    #[test]
    fn ownership_index_values_are_backfilled() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("context.sqlite3");
        let (worker, label) = labeled_worker("worker-a");
        {
            let connection = Connection::open(&database).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE ownership (
                        scope TEXT NOT NULL,
                        worker TEXT NOT NULL,
                        worker_label TEXT NOT NULL,
                        worktree_path TEXT NOT NULL,
                        branch TEXT,
                        owned_globs_json TEXT NOT NULL,
                        owned_globs_preview TEXT NOT NULL DEFAULT '',
                        updated_at INTEGER NOT NULL,
                        PRIMARY KEY (scope, worker)
                    ) STRICT, WITHOUT ROWID;
                    CREATE TABLE ownership_glob_index (
                        scope TEXT NOT NULL,
                        root_component TEXT NOT NULL,
                        worker TEXT NOT NULL,
                        glob_index INTEGER NOT NULL,
                        literal_prefix TEXT NOT NULL,
                        worktree_path TEXT NOT NULL DEFAULT '',
                        PRIMARY KEY (scope, root_component, worker, glob_index)
                    ) STRICT, WITHOUT ROWID;
                    PRAGMA user_version = 12;",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO ownership(
                        scope, worker, worker_label, worktree_path, branch, owned_globs_json,
                        owned_globs_preview, updated_at
                     ) VALUES (?1, ?2, ?3, '/tmp/worktree', NULL, '[\"src/**\"]', 'src/**', 0)",
                    params![scope().storage_key(), worker.to_string(), label.to_string()],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO ownership_glob_index(
                        scope, root_component, worker, glob_index, literal_prefix, worktree_path
                     ) VALUES (?1, 'src', ?2, 0, 'src', '/tmp/worktree')",
                    params![scope().storage_key(), worker.to_string()],
                )
                .unwrap();
        }
        let store = ContextStore::open_database(&database).unwrap();
        let indexed_glob: String = store
            .connection
            .query_row(
                "SELECT owned_glob FROM ownership_glob_values WHERE scope = ?1 LIMIT 1",
                params![scope().storage_key()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(indexed_glob, "src/**");
        let required_literal: String = store
            .connection
            .query_row(
                "SELECT required_literal FROM ownership_glob_index WHERE scope = ?1 LIMIT 1",
                params![scope().storage_key()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(required_literal, "src");
        assert_eq!(
            store
                .ownership_overlaps(scope(), &["src/lib.rs".to_owned()], None)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn borrowed_entry_reads_metadata_and_borrowed_value() {
        let (_dir, mut store) = store();
        let entry = store
            .set_entry(scope(), "contract", "large-value", None)
            .unwrap();
        let borrowed = store
            .with_entry(scope(), "contract", |metadata, value| {
                (metadata.version, metadata.updated_at, value.len())
            })
            .unwrap()
            .unwrap();
        assert_eq!(borrowed, (1, entry.updated_at, "large-value".len()));
        assert!(
            store
                .with_entry(scope(), "missing", |_metadata, value| value.len())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn borrowed_entry_scans_preserve_keys_metadata_and_values() {
        let (_dir, mut store) = store();
        store.set_entry(scope(), "a", "alpha", None).unwrap();
        store.set_entry(scope(), "b", "beta", None).unwrap();
        let rows = store
            .fold_borrowed_entries(scope(), Vec::new(), |mut rows, key, metadata, value| {
                rows.push((key.to_owned(), metadata.version, value.to_owned()));
                rows
            })
            .unwrap();
        assert_eq!(
            rows,
            vec![
                ("a".to_owned(), 1, "alpha".to_owned()),
                ("b".to_owned(), 1, "beta".to_owned())
            ]
        );
    }

    #[test]
    fn streamed_entry_chunks_reconstruct_large_values() {
        let (_dir, mut store) = store();
        let value = format!("{}\r\n{}", "x".repeat(70_000), "y".repeat(70_000));
        store.set_entry(scope(), "large", &value, None).unwrap();
        let (metadata_calls, chunks, rebuilt) = store
            .stream_entry_chunks(
                scope(),
                "large",
                (0usize, 0usize, String::new()),
                |(metadata_calls, chunks, rebuilt), _metadata| {
                    (metadata_calls + 1, chunks, rebuilt)
                },
                |(metadata_calls, mut chunks, mut rebuilt), chunk| {
                    chunks += 1;
                    rebuilt.push_str(chunk);
                    (metadata_calls, chunks, rebuilt)
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(metadata_calls, 1);
        assert!(chunks > 1);
        assert_eq!(rebuilt, value);
        assert!(
            store
                .stream_entry_chunks(
                    scope(),
                    "missing",
                    0usize,
                    |chunks, _metadata| chunks + 1,
                    |chunks, _chunk| chunks + 1,
                )
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn entry_chunks_preserve_empty_unicode_and_crlf_boundaries() {
        let (_dir, mut store) = store();
        store.set_entry(scope(), "empty", "", None).unwrap();
        let empty_chunks = store
            .stream_entry_chunks(
                scope(),
                "empty",
                0usize,
                |chunks, _metadata| chunks,
                |chunks, _chunk| chunks + 1,
            )
            .unwrap()
            .unwrap();
        assert_eq!(empty_chunks, 0);

        let value = format!("{}\r\n{}", "x".repeat(65_535), "é".repeat(40_000));
        store.set_entry(scope(), "boundary", &value, None).unwrap();
        let mut statement = store
            .connection
            .prepare(
                "SELECT value_chunk FROM entry_value_chunks
                 WHERE scope = ?1 AND key = 'boundary' ORDER BY chunk_index",
            )
            .unwrap();
        let chunks = statement
            .query_map(params![scope().storage_key()], |row| {
                row.get::<_, String>(0)
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert!(chunks.len() > 2);
        assert!(!chunks[0].ends_with('\r'));
        assert!(chunks[1].starts_with("\r\n"));
        assert_eq!(chunks.concat(), value);
    }

    #[test]
    fn entry_chunks_ignore_stale_versions_after_legacy_writes() {
        let (_dir, mut store) = store();
        let old_value = "x".repeat(70_000);
        store.set_entry(scope(), "large", &old_value, None).unwrap();
        store
            .connection
            .execute(
                "UPDATE entries
                 SET value = 'new-small', value_preview = 'new-small', version = version + 1
                 WHERE scope = ?1 AND key = 'large'",
                params![scope().storage_key()],
            )
            .unwrap();
        let rebuilt = store
            .stream_entry_chunks(
                scope(),
                "large",
                String::new(),
                |rebuilt, metadata| {
                    assert_eq!(metadata.version, 2);
                    rebuilt
                },
                |mut rebuilt, chunk| {
                    rebuilt.push_str(chunk);
                    rebuilt
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(rebuilt, "new-small");
    }

    #[test]
    fn entry_chunk_streams_cover_mixed_small_and_large_values() {
        let (_dir, mut store) = store();
        store.set_entry(scope(), "a-small", "alpha", None).unwrap();
        store
            .set_entry(scope(), "b-large", &"x".repeat(70_000), None)
            .unwrap();
        let events = store
            .fold_entry_chunk_streams(
                scope(),
                Vec::new(),
                |mut events, key, _metadata| {
                    events.push(format!("entry:{key}"));
                    events
                },
                |mut events, chunk| {
                    events.push(format!("chunk:{}", chunk.len()));
                    events
                },
            )
            .unwrap();
        assert_eq!(events[0], "entry:a-small");
        assert_eq!(events[1], "chunk:5");
        assert!(events.iter().any(|event| event == "entry:b-large"));
        let large_position = events
            .iter()
            .position(|event| event == "entry:b-large")
            .unwrap();
        assert!(
            events[large_position + 1..]
                .iter()
                .any(|event| event == "chunk:65536")
        );
    }

    #[test]
    fn entry_chunks_are_backfilled_when_migrating() {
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
                        value_preview TEXT NOT NULL DEFAULT '',
                        author_worker TEXT,
                        version INTEGER NOT NULL,
                        updated_at INTEGER NOT NULL,
                        PRIMARY KEY (scope, key)
                    ) STRICT, WITHOUT ROWID;
                    PRAGMA user_version = 13;",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO entries(scope, key, value, value_preview, author_worker, version, updated_at)
                     VALUES (?1, 'legacy', ?2, '', NULL, 1, 0)",
                    params![scope().storage_key(), "x".repeat(70_000)],
                )
                .unwrap();
        }
        let store = ContextStore::open_database(&database).unwrap();
        let rebuilt = store
            .stream_entry_chunks(
                scope(),
                "legacy",
                String::new(),
                |rebuilt, _metadata| rebuilt,
                |mut rebuilt, chunk| {
                    rebuilt.push_str(chunk);
                    rebuilt
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(rebuilt, "x".repeat(70_000));
    }

    #[test]
    fn handoff_chunks_are_backfilled_when_migrating() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("context.sqlite3");
        let worker = labeled_worker("worker-a").0.to_string();
        let summary = format!("{}\r\n{}", "x".repeat(65_535), "é".repeat(40_000));
        {
            let connection = Connection::open(&database).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE handoffs (
                        scope TEXT NOT NULL,
                        worker TEXT NOT NULL,
                        worker_label TEXT NOT NULL,
                        summary TEXT NOT NULL,
                        summary_preview TEXT NOT NULL DEFAULT '',
                        changed_files_json TEXT NOT NULL,
                        branch TEXT,
                        verification_status TEXT NOT NULL,
                        open_questions_json TEXT NOT NULL,
                        updated_at INTEGER NOT NULL,
                        PRIMARY KEY (scope, worker)
                    ) STRICT, WITHOUT ROWID;
                    PRAGMA user_version = 14;",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO handoffs(
                        scope, worker, worker_label, summary, summary_preview, changed_files_json,
                        branch, verification_status, open_questions_json, updated_at
                     ) VALUES (?1, ?2, 'worker-a', ?3, '', '[]', NULL, 'ok', '[]', 0)",
                    params![scope().storage_key(), worker, summary],
                )
                .unwrap();
        }
        let store = ContextStore::open_database(&database).unwrap();
        let rebuilt = store
            .fold_handoff_chunk_streams(
                scope(),
                10,
                String::new(),
                |rebuilt, _metadata| rebuilt,
                |mut rebuilt, chunk| {
                    rebuilt.push_str(chunk);
                    rebuilt
                },
            )
            .unwrap();
        assert_eq!(rebuilt, summary);
    }

    #[test]
    fn entry_previews_are_bounded_and_backfilled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("context.sqlite3");
        {
            let connection = rusqlite::Connection::open(&path).unwrap();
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
                    INSERT INTO entries VALUES ('run:00000000-0000-0000-0000-00000000002a', 'large', printf('%.200c', 'x'), 'worker-a', 1, 0);
                    PRAGMA user_version = 3;",
                )
                .unwrap();
        }
        let store = ContextStore::open_database(&path).unwrap();
        let previews = store
            .fold_entry_previews(scope(), Vec::new(), |mut previews, preview| {
                previews.push(preview);
                previews
            })
            .unwrap();
        assert_eq!(previews.len(), 1);
        assert_eq!(previews[0].value_preview.len(), 160);
        assert_eq!(
            store.entry(scope(), "large").unwrap().unwrap().value.len(),
            200
        );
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
    fn handoff_chunk_streams_rebuild_large_summaries() {
        let (_dir, mut store) = store();
        let (worker, label) = labeled_worker("worker-a");
        let summary = format!("{}\r\n{}", "x".repeat(65_535), "é".repeat(40_000));
        let handoff = HandoffRecord {
            worker,
            summary: summary.clone().into(),
            changed_files: vec![PathBuf::from("src/lib.rs")],
            branch: Some("main".into()),
            verification_status: VerificationStatus::Ok,
            open_questions: vec!["done?".into()],
            updated_at: Utc::now(),
        };
        store.record_handoff(scope(), &handoff, &label).unwrap();
        let (metadata_calls, chunks, rebuilt) = store
            .fold_handoff_chunk_streams(
                scope(),
                10,
                (0usize, 0usize, String::new()),
                |(metadata_calls, chunks, rebuilt), metadata| {
                    assert_eq!(metadata.worker, worker);
                    assert_eq!(metadata.changed_files, handoff.changed_files);
                    assert_eq!(metadata.branch, handoff.branch);
                    assert_eq!(metadata.open_questions, handoff.open_questions);
                    (metadata_calls + 1, chunks, rebuilt)
                },
                |(metadata_calls, mut chunks, mut rebuilt), chunk| {
                    chunks += 1;
                    rebuilt.push_str(chunk);
                    (metadata_calls, chunks, rebuilt)
                },
            )
            .unwrap();
        assert_eq!(metadata_calls, 1);
        assert!(chunks > 1);
        assert_eq!(rebuilt, summary);
    }

    #[test]
    fn handoff_chunks_ignore_stale_revisions_after_legacy_writes() {
        let (_dir, mut store) = store();
        let (worker, label) = labeled_worker("worker-a");
        let handoff = HandoffRecord {
            worker,
            summary: "x".repeat(70_000).into(),
            changed_files: Vec::new(),
            branch: None,
            verification_status: VerificationStatus::Ok,
            open_questions: Vec::new(),
            updated_at: Utc::now(),
        };
        store.record_handoff(scope(), &handoff, &label).unwrap();
        store
            .connection
            .execute(
                "UPDATE handoffs SET summary = 'fresh legacy write', updated_at = updated_at + 1
                 WHERE scope = ?1 AND worker = ?2",
                params![scope().storage_key(), worker.to_string()],
            )
            .unwrap();
        let (_, chunks, rebuilt) = store
            .fold_handoff_chunk_streams(
                scope(),
                10,
                (0usize, 0usize, String::new()),
                |(metadata_calls, chunks, rebuilt), _metadata| {
                    (metadata_calls + 1, chunks, rebuilt)
                },
                |(metadata_calls, mut chunks, mut rebuilt), chunk| {
                    chunks += 1;
                    rebuilt.push_str(chunk);
                    (metadata_calls, chunks, rebuilt)
                },
            )
            .unwrap();
        assert_eq!(chunks, 1);
        assert_eq!(rebuilt, "fresh legacy write");
    }

    #[test]
    fn brief_chunks_are_backfilled_when_migrating() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("context.sqlite3");
        let value = "x".repeat(70_000);
        {
            let connection = Connection::open(&database).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE briefs (
                        scope TEXT PRIMARY KEY,
                        goal TEXT NOT NULL,
                        preamble_preview TEXT NOT NULL DEFAULT '',
                        updated_at INTEGER NOT NULL
                    ) STRICT, WITHOUT ROWID;
                    CREATE TABLE brief_items (
                        scope TEXT NOT NULL,
                        kind TEXT NOT NULL,
                        item_index INTEGER NOT NULL,
                        value TEXT NOT NULL,
                        PRIMARY KEY (scope, kind, item_index)
                    ) STRICT;
                    PRAGMA user_version = 15;",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO briefs(scope, goal, preamble_preview, updated_at)
                     VALUES (?1, 'goal', '', 0)",
                    params![scope().storage_key()],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO brief_items(scope, kind, item_index, value)
                     VALUES (?1, 'constraint', 0, ?2)",
                    params![scope().storage_key(), value],
                )
                .unwrap();
        }
        let store = ContextStore::open_database(&database).unwrap();
        let mut chunks = Vec::new();
        store
            .fold_brief_chunk_streams(
                scope(),
                (),
                |_, _| {},
                |_, _, _| {},
                |_, chunk| chunks.push(chunk.to_owned()),
            )
            .unwrap()
            .unwrap();
        assert_eq!(chunks.concat(), format!("goal{}", "x".repeat(70_000)));
    }

    #[test]
    fn brief_chunk_streams_rebuild_large_goal_and_items() {
        let (_dir, mut store) = store();
        let goal = format!("{}\r\n{}", "g".repeat(65_535), "é".repeat(40_000));
        let constraint = format!("{}\\\"{}", "c".repeat(35_000), "d".repeat(35_000));
        store
            .set_brief(
                scope(),
                &goal,
                std::slice::from_ref(&constraint),
                &["cargo test".to_owned()],
            )
            .unwrap();
        let (metadata_calls, events) = store
            .fold_brief_chunk_streams(
                scope(),
                (0usize, Vec::new()),
                |(metadata_calls, events), _updated_at| (metadata_calls + 1, events),
                |(metadata_calls, mut events), kind, index| {
                    events.push(format!("item:{kind}:{index}"));
                    (metadata_calls, events)
                },
                |(metadata_calls, mut events), chunk| {
                    events.push(format!("chunk:{}", chunk.len()));
                    (metadata_calls, events)
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(metadata_calls, 1);
        assert!(events.iter().any(|event| event == "chunk:65536"));
        assert!(events.iter().any(|event| event == "item:constraint:0"));
        assert!(events.iter().any(|event| event == "item:verification:0"));

        let brief = store.brief(scope()).unwrap().unwrap();
        assert_eq!(brief.goal.as_ref(), goal);
        assert_eq!(brief.constraints[0].as_ref(), constraint);
    }

    #[test]
    fn brief_chunks_are_removed_by_legacy_writes() {
        let (_dir, mut store) = store();
        store
            .set_brief(scope(), &"g".repeat(70_000), &["c".repeat(70_000)], &[])
            .unwrap();
        store
            .connection
            .execute(
                "UPDATE briefs SET goal = 'fresh goal' WHERE scope = ?1",
                params![scope().storage_key()],
            )
            .unwrap();
        store
            .connection
            .execute(
                "UPDATE brief_items SET value = 'fresh constraint'
                 WHERE scope = ?1 AND kind = 'constraint' AND item_index = 0",
                params![scope().storage_key()],
            )
            .unwrap();
        let mut chunks = Vec::new();
        store
            .fold_brief_chunk_streams(
                scope(),
                (),
                |_, _| {},
                |_, _, _| {},
                |_, chunk| chunks.push(chunk.to_owned()),
            )
            .unwrap()
            .unwrap();
        assert_eq!(chunks, ["fresh goal", "fresh constraint"]);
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
        let preamble = store.render_preamble(scope(), 4096).unwrap();
        assert!(preamble.contains("Goal: second goal"), "{preamble}");
        assert!(preamble.contains("- constraint"), "{preamble}");
        assert!(preamble.contains("- verify"), "{preamble}");
    }

    #[test]
    fn compact_brief_merge_preserves_unspecified_items() {
        let (_dir, mut store) = store();
        let constraint = format!("constraint-{}-tail", "x".repeat(20000));
        store
            .set_brief(
                scope(),
                "first goal",
                std::slice::from_ref(&constraint),
                &["verify".to_owned()],
            )
            .unwrap();
        store
            .merge_brief_compact(scope(), "second goal", None, None)
            .unwrap();
        let brief = store.brief(scope()).unwrap().unwrap();
        assert_eq!(
            brief.constraints,
            shared_texts(std::slice::from_ref(&constraint))
        );
        assert_eq!(
            brief.verification_commands,
            shared_texts(&["verify".to_owned()])
        );
        let preview: String = store
            .connection
            .query_row(
                "SELECT preamble_preview FROM briefs WHERE scope = ?1",
                params![scope().storage_key()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            preview,
            brief_preamble_preview(
                "second goal",
                &brief.constraints,
                &brief.verification_commands
            )
        );

        store
            .merge_brief_compact(
                scope(),
                "third goal",
                Some(&["replacement".to_owned()]),
                None,
            )
            .unwrap();
        let brief = store.brief(scope()).unwrap().unwrap();
        assert_eq!(brief.constraints, shared_texts(&["replacement".to_owned()]));
        assert_eq!(
            brief.verification_commands,
            shared_texts(&["verify".to_owned()])
        );
    }

    #[test]
    fn preamble_is_bounded_and_omits_values() {
        let (_dir, mut store) = store();
        store
            .set_brief(
                scope(),
                "goal",
                &[format!("constraint-{}-tail", "x".repeat(8192))],
                &["verify".to_owned()],
            )
            .unwrap();
        store
            .set_entry(scope(), "secret-contract", "do-not-inject", None)
            .unwrap();
        let preamble = store.render_preamble(scope(), 240).unwrap();
        assert!(preamble.len() <= 240);
        assert!(preamble.contains("Goal: goal"));
        assert!(preamble.contains("- constraint-"), "{preamble}");
        assert!(!preamble.contains("-tail"), "{preamble}");
        assert!(!preamble.contains("- verify"), "{preamble}");
        assert!(!preamble.contains("do-not-inject"));
    }

    #[test]
    fn larger_preambles_decode_briefs_beyond_the_preview_budget() {
        let (_dir, mut store) = store();
        let constraint = "x".repeat(20000);
        store
            .set_brief(
                scope(),
                "goal",
                std::slice::from_ref(&constraint),
                &["verify".to_owned()],
            )
            .unwrap();
        let preamble = store.render_preamble(scope(), 32768).unwrap();
        assert!(preamble.contains(&constraint), "{preamble}");
        assert!(preamble.contains("- verify"), "{preamble}");
    }

    #[test]
    fn streamed_large_brief_preamble_matches_full_rendering() {
        let (_dir, mut store) = store();
        let constraint = format!("{}😀{}tail", "x".repeat(16300), "y".repeat(4096));
        store
            .set_brief(
                scope(),
                "goal",
                std::slice::from_ref(&constraint),
                &["verify😀".to_owned()],
            )
            .unwrap();
        let brief = store.brief(scope()).unwrap().unwrap();
        for max_bytes in (16385..17000).chain([20000, 32768]) {
            let actual = store.render_preamble(scope(), max_bytes).unwrap();
            let mut expected = String::new();
            push_bounded(&mut expected, "# Shared context\n", max_bytes);
            push_bounded(&mut expected, &format!("Scope: {}\n", scope()), max_bytes);
            push_brief_preamble(
                &mut expected,
                &brief.goal,
                &brief.constraints,
                &brief.verification_commands,
                max_bytes,
            );
            push_bounded(
                &mut expected,
                &format!(
                    "Context keys (fetch values on demand with `hyperlattice context get <key> --run {}`):\n",
                    OrchestrationRunId::from_u128(42)
                ),
                max_bytes,
            );
            assert_eq!(actual, expected, "max_bytes={max_bytes}");
        }
    }

    #[test]
    fn truncated_preamble_lines_do_not_concatenate_sections() {
        let (_dir, mut store) = store();
        store
            .set_brief(
                scope(),
                "goal",
                &[format!("{}😀{}", "x".repeat(10), "x".repeat(20000))],
                &["verify".to_owned()],
            )
            .unwrap();
        store
            .set_ownership(scope(), &ownership_record("worker-a", &["src/**"]))
            .unwrap();
        let preamble = store.render_preamble(scope(), 103).unwrap();
        assert!(preamble.len() <= 103);
        assert!(preamble.contains("\nO"), "{preamble}");
        assert!(!preamble.contains("xOw"), "{preamble}");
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
    fn preamble_uses_bounded_single_line_ownership_previews() {
        let (_dir, mut store) = store();
        let (worker, label) = labeled_worker("worker-a");
        let ownership = OwnershipRecord {
            worker,
            label,
            worktree: PathBuf::from("/tmp/worktree"),
            branch: None,
            globs: vec![
                format!("first\n{}tail", "x".repeat(200)).into(),
                "second-not-injected".into(),
            ],
        };
        store.set_ownership(scope(), &ownership).unwrap();
        let preamble = store.render_preamble(scope(), 4096).unwrap();
        assert!(preamble.contains("worker-a: first"), "{preamble}");
        assert!(!preamble.contains("tail"), "{preamble}");
        assert!(!preamble.contains("second-not-injected"), "{preamble}");
        assert!(!preamble.lines().any(|line| line.len() > 220), "{preamble}");
    }

    #[test]
    fn ownership_previews_preserve_consecutive_spaces() {
        let (_dir, mut store) = store();
        let (worker, label) = labeled_worker("worker-a");
        let ownership = OwnershipRecord {
            worker,
            label,
            worktree: PathBuf::from("/tmp/worktree"),
            branch: None,
            globs: vec!["crates/foo  bar/**".into()],
        };
        store.set_ownership(scope(), &ownership).unwrap();
        let preamble = store.render_preamble(scope(), 4096).unwrap();
        assert!(
            preamble.contains("worker-a: crates/foo  bar/**"),
            "{preamble}"
        );
    }

    #[test]
    fn existing_ownership_is_migrated_for_preamble_previews() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("context.sqlite3");
        {
            let connection = Connection::open(&database).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE ownership (
                        scope TEXT NOT NULL,
                        worker TEXT NOT NULL,
                        worktree_path TEXT,
                        branch TEXT,
                        owned_globs_json TEXT NOT NULL,
                        updated_at INTEGER NOT NULL,
                        PRIMARY KEY (scope, worker)
                    ) STRICT, WITHOUT ROWID;",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO ownership(
                        scope, worker, worktree_path, branch, owned_globs_json, updated_at
                     ) VALUES (?1, 'legacy-owner', '/tmp/legacy-owner', NULL, '[\"legacy-alpha\",\"legacy-beta\"]', 1)",
                    params![scope().storage_key()],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO ownership(
                        scope, worker, worktree_path, branch, owned_globs_json, updated_at
                     ) VALUES (?1, 'empty-owner', '/tmp/empty-owner', NULL, '[]', 1)",
                    params![scope().storage_key()],
                )
                .unwrap();
        }
        let store = ContextStore::open(dir.path()).unwrap();
        let preamble = store.render_preamble(scope(), 4096).unwrap();
        assert!(
            preamble.contains("legacy-owner: legacy-alpha, legacy-beta"),
            "{preamble}"
        );
        let ownership = store.ownership(scope()).unwrap();
        assert!(ownership.iter().any(|record| {
            record.label == WorkerLabel::new("legacy-owner")
                && record
                    .globs
                    .iter()
                    .map(|glob| glob.as_ref())
                    .eq(["legacy-alpha", "legacy-beta"])
        }));
        assert!(ownership.iter().any(|record| {
            record.label == WorkerLabel::new("empty-owner") && record.globs.is_empty()
        }));
        let overlaps = store
            .ownership_overlaps(scope(), &["legacy-alpha".to_owned()], None)
            .unwrap();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(overlaps[0].label, WorkerLabel::new("legacy-owner"));
    }

    #[test]
    fn inline_previews_replace_unicode_line_separators() {
        assert_eq!(
            inline_text("start\u{2028}middle\u{2029}end"),
            "start middle end"
        );
    }

    #[test]
    fn ownership_overlap_prefix_filter_skips_disjoint_claim_payloads() {
        let (_dir, store) = store();
        let scope_key = scope().storage_key();
        let worker = labeled_worker("worker-a").0.to_string();
        store
            .connection
            .execute(
                "INSERT INTO ownership(
                    scope, worker, worker_label, worktree_path, branch, owned_globs_json,
                    owned_globs_preview, updated_at
                 ) VALUES (?1, ?2, 'worker-a', '/tmp/worktree', NULL, 'not-json', 'other', 0)",
                params![scope_key, worker],
            )
            .unwrap();
        store
            .connection
            .execute(
                "INSERT INTO ownership_glob_index(
                    scope, root_component, worker, glob_index, literal_prefix
                 ) VALUES (?1, 'src', ?2, 0, 'src/other')",
                params![scope_key, worker],
            )
            .unwrap();
        store
            .connection
            .execute(
                "INSERT INTO ownership_glob_values(scope, worker, glob_index, owned_glob)
                 VALUES (?1, ?2, 0, 'src/other')",
                params![scope_key, worker],
            )
            .unwrap();
        assert!(
            store
                .ownership_overlaps(scope(), &["src/lib.rs".to_owned()], None)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn ownership_overlap_streams_dedupe_legacy_duplicate_rows_and_requests() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("context.sqlite3");
        let (worker, label) = labeled_worker("worker-a");
        {
            let connection = Connection::open(&database).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE ownership (
                        scope TEXT NOT NULL,
                        worker TEXT NOT NULL,
                        worker_label TEXT NOT NULL DEFAULT '',
                        worktree_path TEXT,
                        branch TEXT,
                        owned_globs_json TEXT NOT NULL,
                        owned_globs_preview TEXT NOT NULL DEFAULT '',
                        updated_at INTEGER NOT NULL,
                        PRIMARY KEY (scope, worker)
                    ) STRICT, WITHOUT ROWID;
                    CREATE TABLE ownership_glob_index (
                        scope TEXT NOT NULL,
                        root_component TEXT NOT NULL,
                        worker TEXT NOT NULL,
                        glob_index INTEGER NOT NULL,
                        literal_prefix TEXT NOT NULL,
                        PRIMARY KEY (scope, root_component, worker, glob_index)
                    ) STRICT, WITHOUT ROWID;
                    PRAGMA user_version = 9;",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO ownership(
                        scope, worker, worker_label, worktree_path, branch, owned_globs_json,
                        owned_globs_preview, updated_at
                     ) VALUES (?1, ?2, ?3, '/tmp/worktree', NULL, ?4, 'src/**', 0)",
                    params![
                        scope().storage_key(),
                        worker.to_string(),
                        label.to_string(),
                        serde_json::to_string(&["src/**", "src/**"]).unwrap()
                    ],
                )
                .unwrap();
            for glob_index in 0..2 {
                connection
                    .execute(
                        "INSERT INTO ownership_glob_index(
                            scope, root_component, worker, glob_index, literal_prefix
                         ) VALUES (?1, 'src', ?2, ?3, 'src')",
                        params![scope().storage_key(), worker.to_string(), glob_index],
                    )
                    .unwrap();
            }
        }
        let store = ContextStore::open_database(&database).unwrap();
        assert_eq!(store.ownership(scope()).unwrap()[0].globs.len(), 1);
        let indexed_worktree: String = store
            .connection
            .query_row(
                "SELECT worktree_path FROM ownership_glob_index WHERE scope = ?1 LIMIT 1",
                params![scope().storage_key()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(indexed_worktree, "/tmp/worktree");
        let requested = vec!["src/**".to_owned(), "src/**".to_owned()];
        let collected = store.ownership_overlaps(scope(), &requested, None).unwrap();
        assert_eq!(collected.len(), 1);
        let rows = store
            .fold_ownership_overlaps(scope(), &requested, None, 0usize, |rows, _| rows + 1)
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[test]
    fn claim_ownership_streams_atomic_overlap_results() {
        let (_dir, mut store) = store();
        store
            .set_ownership(scope(), &ownership_record("worker-a", &["src/**"]))
            .unwrap();
        let rows = store
            .claim_ownership_with_overlap_fold(
                scope(),
                &ownership_record("worker-b", &["src/lib.rs"]),
                0usize,
                |rows, overlap| {
                    assert_eq!(overlap.owned_glob, "src/**");
                    rows + 1
                },
            )
            .unwrap();
        assert_eq!(rows, 1);
        assert_eq!(store.ownership(scope()).unwrap().len(), 2);
    }

    #[test]
    fn ownership_stream_emits_records_before_their_globs() {
        let (_dir, mut store) = store();
        store
            .set_ownership(
                scope(),
                &ownership_record("worker-a", &["src/**", "docs/**"]),
            )
            .unwrap();
        let events = store
            .fold_ownership_stream(
                scope(),
                Vec::new(),
                |mut events, _record| {
                    events.push("record".to_owned());
                    events
                },
                |mut events, glob| {
                    events.push(glob.to_owned());
                    events
                },
            )
            .unwrap();
        assert_eq!(events, vec!["record", "src/**", "docs/**"]);
    }

    #[test]
    fn batched_ownership_overlaps_match_prefix_cartesian_product() {
        let (_dir, mut store) = store();
        let owned_globs = [
            "src/**",
            "src/alpha/**",
            "src/alpha/beta/**",
            "src/foo/**",
            "docs/**",
            "**",
        ];
        store
            .set_ownership(scope(), &ownership_record("worker-a", &owned_globs))
            .unwrap();
        let requested = vec![
            "src/**".to_owned(),
            "src/alpha/x/**".to_owned(),
            "src/alphanumeric/**".to_owned(),
            "src/foo-bar/**".to_owned(),
            "src/foo/main.rs".to_owned(),
            "docs/guide/**".to_owned(),
            "other/**".to_owned(),
            "**".to_owned(),
        ];
        let overlaps = store.ownership_overlaps(scope(), &requested, None).unwrap();
        let actual = overlaps
            .iter()
            .map(|overlap| {
                (
                    overlap.owned_glob.to_string(),
                    overlap.requested_glob.to_string(),
                )
            })
            .collect::<std::collections::BTreeSet<_>>();
        let mut expected = std::collections::BTreeSet::new();
        for owned_glob in owned_globs {
            let owned_prefix = ownership_literal_prefix(owned_glob);
            for requested_glob in &requested {
                let requested_prefix = ownership_literal_prefix(requested_glob);
                if literal_prefixes_overlap(&owned_prefix, &requested_prefix) {
                    expected.insert((owned_glob.to_owned(), requested_glob.clone()));
                }
            }
        }
        assert_eq!(actual, expected);
    }

    #[test]
    fn ownership_overlaps_detect_nested_claims_and_exclude_current_worker() {
        let (_dir, mut store) = store();
        for (worker, glob) in [
            ("worker-a", "crates/engine/**"),
            ("worker-b", "crates/core/**"),
        ] {
            store
                .set_ownership(scope(), &ownership_record(worker, &[glob]))
                .unwrap();
        }

        let requested = vec!["crates/engine/src/**".to_owned()];
        let overlaps = store.ownership_overlaps(scope(), &requested, None).unwrap();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(overlaps[0].label, WorkerLabel::new("worker-a"));
        assert_eq!(overlaps[0].owned_glob, "crates/engine/**");
        let excluded = store
            .ownership_overlaps(scope(), &requested, Some(&labeled_worker("worker-a").0))
            .unwrap();
        assert!(excluded.is_empty());

        let broad = store
            .ownership_overlaps(scope(), &["**".to_owned()], None)
            .unwrap();
        assert_eq!(broad.len(), 2);
        assert!(
            store
                .ownership_overlaps(scope(), &["crates/other/**".to_owned()], None)
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .ownership_overlaps(scope(), &[String::new()], None)
                .is_err()
        );
    }

    #[test]
    fn ownership_edit_overlaps_do_not_require_character_class_text() {
        let (_dir, mut store) = store();
        store
            .set_ownership(
                scope(),
                &ownership_record("worker-a", &["src/[[:digit:]abcdef]*.rs"]),
            )
            .unwrap();
        let overlaps = store
            .ownership_edit_overlaps(scope(), &[PathBuf::from("src/1.rs")], None)
            .unwrap();
        assert_eq!(overlaps.len(), 1);
    }

    #[test]
    fn ownership_edit_overlaps_normalize_required_literals_in_dot_globs() {
        let (_dir, mut store) = store();
        store
            .set_ownership(scope(), &ownership_record("worker-a", &["./**"]))
            .unwrap();
        let overlaps = store
            .ownership_edit_overlaps(scope(), &[PathBuf::from("src/Makefile")], None)
            .unwrap();
        assert_eq!(overlaps.len(), 1);
    }

    #[test]
    fn ownership_edit_overlaps_keep_literal_text_after_bracketed_paths() {
        let (_dir, mut store) = store();
        store
            .set_ownership(scope(), &ownership_record("worker-a", &["app/**/page.tsx"]))
            .unwrap();
        let overlaps = store
            .ownership_edit_overlaps(scope(), &[PathBuf::from("app/blog/[slug]/page.tsx")], None)
            .unwrap();
        assert_eq!(overlaps.len(), 1);
    }

    #[test]
    fn ownership_edit_overlaps_match_changed_files_to_other_workers() {
        let (_dir, mut store) = store();
        store
            .set_ownership(
                scope(),
                &ownership_record("worker-a", &["crates/engine/**"]),
            )
            .unwrap();
        let files = vec![PathBuf::from("crates/engine/src/context.rs")];
        let overlaps = store
            .ownership_edit_overlaps(scope(), &files, Some(&labeled_worker("worker-b").0))
            .unwrap();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(overlaps[0].label, WorkerLabel::new("worker-a"));
        assert_eq!(overlaps[0].owned_glob, "crates/engine/**");
        assert_eq!(overlaps[0].changed_file, "crates/engine/src/context.rs");
        let duplicated = vec![
            PathBuf::from("crates/engine/src/context.rs"),
            PathBuf::from("crates/engine/src/context.rs"),
        ];
        assert_eq!(
            store
                .ownership_edit_overlaps(scope(), &duplicated, None)
                .unwrap()
                .len(),
            1
        );
        let borrowed = store
            .fold_ownership_edit_overlaps(scope(), &duplicated, None, 0usize, |count, _| count + 1)
            .unwrap();
        assert_eq!(borrowed, 1);
        assert!(
            store
                .ownership_edit_overlaps(scope(), &[PathBuf::from("crates/core/src/lib.rs")], None,)
                .unwrap()
                .is_empty()
        );

        let (handoff_worker, handoff_label) = labeled_worker("worker-b");
        let handoff = HandoffRecord {
            worker: handoff_worker,
            summary: "edited engine".into(),
            changed_files: files,
            branch: None,
            verification_status: VerificationStatus::Ok,
            open_questions: vec![],
            updated_at: chrono::Utc::now(),
        };
        let overlaps = store
            .record_handoff_with_overlaps(scope(), &handoff, &handoff_label)
            .unwrap();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(store.handoffs(scope()).unwrap().len(), 1);
    }

    #[test]
    fn ownership_edit_overlaps_batch_multiple_relative_files() {
        let (_dir, mut store) = store();
        store
            .set_ownership(
                scope(),
                &ownership_record("worker-a", &["crates/engine/**", "src/*.rs", "docs/**"]),
            )
            .unwrap();
        let files = vec![
            PathBuf::from("crates/engine/src/context.rs"),
            PathBuf::from("src/lib.rs"),
            PathBuf::from("README.md"),
        ];
        let overlaps = store
            .ownership_edit_overlaps(scope(), &files, None)
            .unwrap();
        assert_eq!(overlaps.len(), 2);
        assert!(overlaps.iter().any(|overlap| overlap.changed_file
            == "crates/engine/src/context.rs"
            && overlap.owned_glob == "crates/engine/**"));
        assert!(overlaps.iter().any(
            |overlap| overlap.changed_file == "src/lib.rs" && overlap.owned_glob == "src/*.rs"
        ));
    }

    #[test]
    fn record_handoff_streams_atomic_edit_overlap_results() {
        let (_dir, mut store) = store();
        store
            .set_ownership(scope(), &ownership_record("worker-a", &["src/**"]))
            .unwrap();
        let (worker, label) = labeled_worker("worker-b");
        let handoff = HandoffRecord {
            worker,
            summary: "summary".into(),
            changed_files: vec![PathBuf::from("src/lib.rs")],
            branch: None,
            verification_status: VerificationStatus::Ok,
            open_questions: Vec::new(),
            updated_at: Utc::now(),
        };
        let rows = store
            .record_handoff_with_overlap_fold(scope(), &handoff, &label, 0usize, |rows, overlap| {
                assert_eq!(overlap.owned_glob, "src/**");
                rows + 1
            })
            .unwrap();
        assert_eq!(rows, 1);
        assert_eq!(store.handoffs(scope()).unwrap().len(), 1);
    }

    #[test]
    fn record_handoff_batches_edit_overlaps_inside_write_transaction() {
        let (_dir, mut store) = store();
        store
            .set_ownership(scope(), &ownership_record("worker-a", &["src/**"]))
            .unwrap();
        let (worker, label) = labeled_worker("worker-b");
        let handoff = HandoffRecord {
            worker,
            summary: "summary".into(),
            changed_files: vec![PathBuf::from("src/lib.rs"), PathBuf::from("src/main.rs")],
            branch: None,
            verification_status: VerificationStatus::Ok,
            open_questions: Vec::new(),
            updated_at: Utc::now(),
        };
        let rows = store
            .record_handoff_with_overlap_fold(scope(), &handoff, &label, 0usize, |rows, _| rows + 1)
            .unwrap();
        assert_eq!(rows, 2);
    }

    #[test]
    fn duplicate_claim_globs_produce_one_edit_overlap() {
        let (_dir, mut store) = store();
        store
            .set_ownership(
                scope(),
                &ownership_record("worker-a", &["src/**", "src/**"]),
            )
            .unwrap();
        let overlaps = store
            .ownership_edit_overlaps(scope(), &[PathBuf::from("src/lib.rs")], None)
            .unwrap();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(store.ownership(scope()).unwrap()[0].globs.len(), 1);
    }

    #[test]
    fn edit_overlap_prefix_filter_skips_unrelated_claim_payloads() {
        let (_dir, store) = store();
        let scope_key = scope().storage_key();
        let worker = labeled_worker("worker-a").0.to_string();
        store
            .connection
            .execute(
                "INSERT INTO ownership(
                    scope, worker, worker_label, worktree_path, branch, owned_globs_json,
                    owned_globs_preview, updated_at
                 ) VALUES (?1, ?2, 'worker-a', '/tmp/worktree', NULL, 'not-json', 'other', 0)",
                params![scope_key, worker],
            )
            .unwrap();
        store
            .connection
            .execute(
                "INSERT INTO ownership_glob_index(
                    scope, root_component, worker, glob_index, literal_prefix
                 ) VALUES (?1, 'src', ?2, 0, 'src/other')",
                params![scope_key, worker],
            )
            .unwrap();
        store
            .connection
            .execute(
                "INSERT INTO ownership_glob_values(scope, worker, glob_index, owned_glob)
                 VALUES (?1, ?2, 0, 'src/other')",
                params![scope_key, worker],
            )
            .unwrap();
        assert!(
            store
                .ownership_edit_overlaps(scope(), &[PathBuf::from("src/lib.rs")], None)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn ownership_edit_overlaps_resolve_parent_components_in_worktrees() {
        let (dir, mut store) = store();
        let worktree = dir.path().join("project");
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worktree: worktree.join("nested/.."),
                    ..ownership_record("worker-a", &["src/**"])
                },
            )
            .unwrap();
        let absolute = worktree.join("src/lib.rs");
        assert_eq!(
            store
                .ownership_edit_overlaps(scope(), &[absolute], None)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn ownership_edit_overlaps_relativize_sibling_worktree_paths() {
        let (_dir, mut store) = store();
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worktree: PathBuf::from("/tmp/worktree-a"),
                    ..ownership_record("worker-a", &["src/**"])
                },
            )
            .unwrap();
        let changed = PathBuf::from("/tmp/worktree-b/src/lib.rs");
        assert!(
            store
                .ownership_edit_overlaps(scope(), std::slice::from_ref(&changed), None)
                .unwrap()
                .is_empty()
        );
        let overlaps = store
            .ownership_edit_overlaps_with_worktree(
                scope(),
                &[changed],
                Path::new("/tmp/worktree-b"),
                None,
            )
            .unwrap();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(overlaps[0].owned_glob, "src/**");
    }

    #[test]
    fn ownership_edit_overlaps_include_owner_relative_nested_worktrees() {
        let (_dir, mut store) = store();
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worktree: PathBuf::from("/tmp/worktrees"),
                    ..ownership_record("worker-a", &["nested/src/**"])
                },
            )
            .unwrap();
        let overlaps = store
            .ownership_edit_overlaps_with_worktree(
                scope(),
                &[PathBuf::from("/tmp/worktrees/nested/src/lib.rs")],
                Path::new("/tmp/worktrees/nested"),
                None,
            )
            .unwrap();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(overlaps[0].owned_glob, "nested/src/**");
    }

    #[cfg(windows)]
    #[test]
    fn ownership_edit_overlaps_include_owner_relative_nested_windows_worktrees() {
        let (_dir, mut store) = store();
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worktree: PathBuf::from(r"C:\worktrees"),
                    ..ownership_record("worker-a", &["nested/src/**"])
                },
            )
            .unwrap();
        let overlaps = store
            .ownership_edit_overlaps_with_worktree(
                scope(),
                &[PathBuf::from(r"C:\worktrees\nested\src\lib.rs")],
                Path::new(r"C:\worktrees\nested"),
                None,
            )
            .unwrap();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(overlaps[0].owned_glob, "nested/src/**");
    }

    #[cfg(unix)]
    #[test]
    fn ownership_edit_overlaps_canonicalize_symlinked_editor_roots() {
        use std::os::unix::fs::symlink;

        let (dir, mut store) = store();
        let target = dir.path().join("target-worktree");
        std::fs::create_dir_all(target.join("src")).unwrap();
        let changed = target.join("src/lib.rs");
        std::fs::write(&changed, "fn lib() {}").unwrap();
        let link = dir.path().join("linked-worktree");
        symlink(&target, &link).unwrap();
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worktree: PathBuf::from("/tmp/owner-worktree"),
                    ..ownership_record("worker-a", &["src/**"])
                },
            )
            .unwrap();
        let overlaps = store
            .ownership_edit_overlaps_with_worktree(scope(), &[link.join("src/lib.rs")], &link, None)
            .unwrap();
        assert_eq!(overlaps.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn ownership_edit_overlaps_match_symlink_paths_and_targets() {
        use std::os::unix::fs::symlink;

        let (dir, mut store) = store();
        let owner_root = dir.path().join("owner");
        let target_root = dir.path().join("target");
        std::fs::create_dir_all(&owner_root).unwrap();
        std::fs::create_dir_all(&target_root).unwrap();
        let target = target_root.join("target.rs");
        std::fs::write(&target, "fn target() {}").unwrap();
        let link = owner_root.join("link.rs");
        symlink(&target, &link).unwrap();
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worktree: owner_root.clone(),
                    ..ownership_record("worker-a", &["link.rs"])
                },
            )
            .unwrap();
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worktree: target_root,
                    ..ownership_record("worker-b", &["target.rs"])
                },
            )
            .unwrap();

        let overlaps = store
            .ownership_edit_overlaps_with_worktree(scope(), &[link], &owner_root, None)
            .unwrap();
        let mut globs = overlaps
            .iter()
            .map(|overlap| overlap.owned_glob.as_str())
            .collect::<Vec<_>>();
        globs.sort_unstable();
        assert_eq!(globs, ["link.rs", "target.rs"]);
    }

    #[cfg(unix)]
    #[test]
    fn ownership_edit_overlaps_resolve_symlinked_worktree_parents() {
        use std::os::unix::fs::symlink;

        let (dir, mut store) = store();
        let target = dir.path().join("target/project");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(dir.path().join("target/dir")).unwrap();
        symlink(dir.path().join("target/dir"), dir.path().join("link")).unwrap();
        let spelled_worktree = dir.path().join("link/../project");
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worktree: spelled_worktree,
                    ..ownership_record("worker-a", &["src/**"])
                },
            )
            .unwrap();
        assert_eq!(
            store
                .ownership_edit_overlaps(scope(), &[target.join("src/lib.rs")], None)
                .unwrap()
                .len(),
            1
        );
        let lexical_parent_file = dir.path().join("project/src/lib.rs");
        assert!(
            store
                .ownership_edit_overlaps(scope(), &[lexical_parent_file], None)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn ownership_edit_overlaps_normalize_dot_globs_and_worktree_absolute_paths() {
        let (dir, mut store) = store();
        store
            .set_ownership(
                scope(),
                &OwnershipRecord {
                    worktree: dir.path().to_path_buf(),
                    ..ownership_record("worker-a", &["./src/**"])
                },
            )
            .unwrap();
        assert_eq!(
            store
                .ownership_edit_overlaps(scope(), &[PathBuf::from("src/lib.rs")], None)
                .unwrap()
                .len(),
            1
        );
        let absolute = dir.path().join("src/lib.rs");
        assert_eq!(
            store
                .ownership_edit_overlaps(scope(), &[absolute], None)
                .unwrap()
                .len(),
            1
        );
        let nested_absolute = dir.path().join("crates/engine/src/lib.rs");
        assert!(
            store
                .ownership_edit_overlaps(scope(), &[nested_absolute], None)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn ownership_overlap_prefixes_normalize_current_directory_components() {
        assert_eq!(
            ownership_literal_prefix("crates/./engine/**"),
            "crates/engine"
        );

        let (_dir, mut store) = store();
        store
            .set_ownership(
                scope(),
                &ownership_record("worker-a", &["crates/./engine/**"]),
            )
            .unwrap();
        let overlaps = store
            .ownership_overlaps(scope(), &["crates/engine/src/**".to_owned()], None)
            .unwrap();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(overlaps[0].owned_glob, "crates/./engine/**");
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
    fn invalid_keys_are_rejected() {
        let (_dir, mut store) = store();
        assert!(store.set_entry(scope(), "", "value", None).is_err());
        assert!(store.set_entry(scope(), "bad\nkey", "value", None).is_err());
    }
}

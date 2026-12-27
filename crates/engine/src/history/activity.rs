//! Follows a session log and reports which files each tool call touched, and when.
//!
//! The display readers in this module turn a transcript into prose. Attribution needs
//! something narrower: structured paths with the time span of the call that touched them,
//! read incrementally while the agent is still writing the log.

use super::{Source, scan_header, tool_kind};
use chrono::{DateTime, Duration, Utc};
use hl_core::ToolKind;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// How far back a new follower starts, so that it learns the current turn state and the
/// start times of calls that are still running.
const LOOKBACK_BYTES: u64 = 1024 * 1024;
const LOOKBACK_ROWS: i64 = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
}

/// How the log knows about a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    /// The tool call names the file it edits.
    Direct,
    /// The file changed while a shell command ran, so something else may have changed it.
    Shell,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Touch {
    pub call: String,
    pub path: PathBuf,
    pub access: Access,
    pub via: Via,
    pub started: DateTime<Utc>,
    pub finished: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Activity {
    TurnStarted(DateTime<Utc>),
    TurnEnded(DateTime<Utc>),
    Touched(Touch),
    /// Ends every touch reported for `call` that had no finish time.
    Finished {
        call: String,
        at: DateTime<Utc>,
    },
}

#[derive(Default)]
pub struct SessionOrigin {
    pub program: Option<String>,
    pub is_subagent: bool,
}

/// Read both fields in one pass. A fork is not necessarily a child agent.
pub fn session_origin(source: &Source) -> SessionOrigin {
    let mut result = SessionOrigin::default();
    let (path, marker) = match source {
        Source::Claude(path) => (path, "entrypoint"),
        Source::Codex(path) => (path, "session_meta"),
        _ => return result,
    };
    scan_header(path, |line| {
        if (line.contains(marker) || line.contains("isSidechain"))
            && let Ok(entry) = serde_json::from_str::<Value>(line)
        {
            if matches!(source, Source::Claude(_)) {
                result.is_subagent |= entry["isSidechain"] == true;
                result.program = entry["entrypoint"].as_str().map(str::to_owned);
            } else if entry["type"] == "session_meta" {
                let meta = &entry["payload"];
                result.program = meta["originator"].as_str().map(str::to_owned);
                result.is_subagent = meta["source"].get("subagent").is_some()
                    || meta["source"] == "subagent"
                    || meta["agent_path"]
                        .as_str()
                        .is_some_and(|path| !path.is_empty() && path != "/root");
                return false;
            }
        }
        result.program.is_none()
    });
    result
}

/// Logs written by subagents of a session. Their edits belong to the parent thread.
pub fn subagent_logs(source: &Source) -> Vec<PathBuf> {
    let Source::Claude(path) = source else {
        return Vec::new();
    };
    std::fs::read_dir(path.with_extension("").join("subagents"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect()
}

pub struct Follower {
    pub goal: Option<String>,
    pub plan: Vec<String>,
    pub reads: HashMap<PathBuf, DateTime<Utc>>,
    source: Source,
    cwd: PathBuf,
    position: u64,
    /// Start times of calls that have not reported a result.
    running: HashMap<String, DateTime<Utc>>,
    polled: DateTime<Utc>,
}

impl Follower {
    /// Follows a session from shortly before its current end.
    pub fn recent(source: Source, cwd: PathBuf) -> Self {
        let position = match &source {
            Source::Claude(path) | Source::Codex(path) | Source::Pi(path) => {
                std::fs::metadata(path).map_or(0, |meta| meta.len().saturating_sub(LOOKBACK_BYTES))
            }
            Source::Devin { db, id } => last_row(db, "message_nodes", "row_id", Some(id))
                .saturating_sub(LOOKBACK_ROWS) as u64,
            Source::Cursor { db, .. } => {
                last_row(db, "blobs", "rowid", None).saturating_sub(LOOKBACK_ROWS) as u64
            }
        };
        Self::resume(source, cwd, position)
    }

    pub fn resume(source: Source, cwd: PathBuf, position: u64) -> Self {
        Self {
            source,
            cwd,
            position,
            running: HashMap::new(),
            goal: None,
            plan: Vec::new(),
            reads: HashMap::new(),
            polled: Utc::now(),
        }
    }

    pub fn source(&self) -> &Source {
        &self.source
    }

    pub fn position(&self) -> u64 {
        self.position
    }

    /// Reads everything logged since the last poll.
    pub fn poll(&mut self) -> Result<Vec<Activity>, String> {
        let mut out = Vec::new();
        match self.source.clone() {
            Source::Claude(path) => self.poll_lines(&path, &mut out, Self::claude)?,
            Source::Codex(path) => self.poll_lines(&path, &mut out, Self::codex)?,
            Source::Pi(path) => self.poll_lines(&path, &mut out, Self::pi)?,
            Source::Devin { db, id } => self.poll_devin(&db, &id, &mut out)?,
            Source::Cursor { db, .. } => self.poll_cursor(&db, &mut out)?,
        }
        self.polled = Utc::now();
        self.reads
            .retain(|_, at| *at > self.polled - Duration::minutes(15));
        for entry in &out {
            if let Activity::Touched(t) = entry
                && t.access == Access::Read
                && self.reads.len() < 256
            {
                self.reads.insert(t.path.clone(), t.started);
            }
        }
        Ok(out)
    }

    fn poll_lines(
        &mut self,
        path: &Path,
        out: &mut Vec<Activity>,
        read: fn(&mut Self, &Value, &mut Vec<Activity>),
    ) -> Result<(), String> {
        let error = |error: std::io::Error| format!("{}: {error}", path.display());
        let file = std::fs::File::open(path).map_err(error)?;
        let length = file.metadata().map_err(error)?.len();
        if length < self.position {
            // The log was rewritten. Start again at its end instead of replaying it.
            self.position = length;
            return Ok(());
        }
        let new = length - self.position;
        if new == 0 {
            return Ok(());
        }
        // Most polls find a few records, and a thread can have many subagent logs.
        let capacity = new.clamp(1024, 64 * 1024) as usize;
        let mut reader = BufReader::with_capacity(capacity, file);
        reader.seek(SeekFrom::Start(self.position)).map_err(error)?;
        let mut line = Vec::new();
        loop {
            line.clear();
            let read_bytes = reader.read_until(b'\n', &mut line).map_err(error)?;
            if read_bytes == 0 || line.last() != Some(&b'\n') {
                // Leave a half-written record for the next poll.
                return Ok(());
            }
            self.position += read_bytes as u64;
            // A lookback can land inside a record, which then fails to parse.
            if let Ok(entry) = serde_json::from_slice::<Value>(&line) {
                read(self, &entry, out);
            }
        }
    }

    fn pi(&mut self, entry: &Value, out: &mut Vec<Activity>) {
        if entry["type"] != "message" {
            return;
        }
        let message = &entry["message"];
        // The outer timestamp records when Pi persisted the completed message.
        let Some(at) = timestamp(entry).or_else(|| {
            message["timestamp"]
                .as_i64()
                .and_then(DateTime::from_timestamp_millis)
        }) else {
            return;
        };
        match message["role"].as_str() {
            Some("user") => {
                self.set_goal(&super::pi::text(&message["content"]));
                out.push(Activity::TurnStarted(at));
            }
            Some("assistant") => {
                let mut called = false;
                for block in message["content"].as_array().into_iter().flatten() {
                    if block["type"] == "toolCall"
                        && let (Some(id), Some(name)) =
                            (block["id"].as_str(), block["name"].as_str())
                    {
                        called = true;
                        self.call(id, name, &block["arguments"], at, out);
                    }
                }
                if matches!(message["stopReason"].as_str(), Some("aborted" | "error"))
                    || (!called && message["stopReason"] != "toolUse")
                {
                    out.push(Activity::TurnEnded(at));
                }
            }
            Some("toolResult") => {
                if let Some(id) = message["toolCallId"].as_str() {
                    self.finish(id, at, out);
                }
            }
            _ => {}
        }
    }

    fn claude(&mut self, entry: &Value, out: &mut Vec<Activity>) {
        let Some(at) = timestamp(entry) else {
            return;
        };
        let content = &entry["message"]["content"];
        let blocks = content.as_array().map(Vec::as_slice).unwrap_or_default();
        match entry["type"].as_str() {
            Some("assistant") => {
                for block in blocks.iter().filter(|block| block["type"] == "tool_use") {
                    let name = block["name"].as_str().unwrap_or_default();
                    let id = block["id"].as_str().unwrap_or_default();
                    self.call(id, name, &block["input"], at, out);
                }
                if !matches!(
                    entry["message"]["stop_reason"].as_str(),
                    None | Some("tool_use" | "pause_turn")
                ) {
                    out.push(Activity::TurnEnded(at));
                }
            }
            Some("user") if entry["isMeta"] != true => {
                let mut results = false;
                for block in blocks.iter().filter(|block| block["type"] == "tool_result") {
                    results = true;
                    let id = block["tool_use_id"].as_str().unwrap_or_default();
                    let started = self.running.remove(id).unwrap_or(at);
                    let changed = &entry["toolUseResult"]["bashEditDiff"];
                    for path in changed["files"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|file| &file["filePath"])
                        .chain(changed["changedFiles"].as_array().into_iter().flatten())
                        .filter_map(Value::as_str)
                    {
                        let touch = Touch {
                            call: id.to_owned(),
                            path: self.cwd.join(path),
                            access: Access::Write,
                            via: Via::Shell,
                            started,
                            finished: Some(at),
                        };
                        if !out.contains(&Activity::Touched(touch.clone())) {
                            out.push(Activity::Touched(touch));
                        }
                    }
                    out.push(Activity::Finished {
                        call: id.to_owned(),
                        at,
                    });
                }
                let text = content
                    .as_str()
                    .or_else(|| blocks.iter().find_map(|block| block["text"].as_str()));
                match text {
                    Some(text) if text.starts_with("[Request interrupted") => {
                        out.push(Activity::TurnEnded(at));
                    }
                    Some(text) if !results => {
                        self.set_goal(text);
                        out.push(Activity::TurnStarted(at))
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn codex(&mut self, entry: &Value, out: &mut Vec<Activity>) {
        let Some(at) = timestamp(entry) else {
            return;
        };
        let payload = &entry["payload"];
        let kind = payload["type"].as_str().unwrap_or_default();
        match (entry["type"].as_str(), kind) {
            (Some("event_msg"), "user_message") => {
                if let Some(text) = payload["message"].as_str() {
                    self.set_goal(text)
                }
            }
            (Some("event_msg"), "task_started") => out.push(Activity::TurnStarted(at)),
            (Some("event_msg"), "task_complete" | "turn_aborted") => {
                out.push(Activity::TurnEnded(at));
            }
            (Some("event_msg"), "item_completed") => {
                let item = &payload["item"];
                if item["type"] != "FileChange" || item["status"] == "failed" {
                    return;
                }
                let millis = |key: &str| {
                    payload[key]
                        .as_i64()
                        .and_then(DateTime::from_timestamp_millis)
                };
                let started = millis("started_at_ms").unwrap_or(at);
                let finished = Some(millis("completed_at_ms").unwrap_or(at));
                for (path, change) in item["changes"].as_object().into_iter().flatten() {
                    for path in [Some(path.as_str()), change["move_path"].as_str()]
                        .into_iter()
                        .flatten()
                    {
                        out.push(Activity::Touched(Touch {
                            call: item["id"].as_str().unwrap_or_default().to_owned(),
                            path: self.cwd.join(path),
                            access: Access::Write,
                            via: Via::Direct,
                            started,
                            finished,
                        }));
                    }
                }
            }
            (Some("response_item"), "function_call" | "custom_tool_call") => {
                let input = match kind {
                    "function_call" => &payload["arguments"],
                    _ => &payload["input"],
                };
                let parsed = input
                    .as_str()
                    .and_then(|text| serde_json::from_str::<Value>(text).ok());
                self.call(
                    payload["call_id"].as_str().unwrap_or_default(),
                    payload["name"].as_str().unwrap_or_default(),
                    parsed.as_ref().unwrap_or(input),
                    at,
                    out,
                );
            }
            (Some("response_item"), "function_call_output" | "custom_tool_call_output") => {
                self.finish(payload["call_id"].as_str().unwrap_or_default(), at, out);
            }
            _ => {}
        }
    }

    fn poll_devin(&mut self, db: &Path, id: &str, out: &mut Vec<Activity>) -> Result<(), String> {
        let rows = rows_after(
            db,
            "SELECT row_id, chat_message, created_at FROM message_nodes \
             WHERE row_id > ?1 AND session_id = ?2 ORDER BY row_id",
            params![self.position as i64, id],
            |row| Ok((row.get(0)?, row.get::<_, String>(1)?, row.get(2)?)),
        )?;
        for (row, message, created) in rows {
            let (row, created): (i64, i64) = (row, created);
            self.position = row as u64;
            let (Ok(message), Some(at)) = (
                serde_json::from_str::<Value>(&message),
                DateTime::from_timestamp(created, 0),
            ) else {
                continue;
            };
            match message["role"].as_str() {
                Some("user") => {
                    if let Some(text) = message["content"].as_str() {
                        self.set_goal(text)
                    }
                    out.push(Activity::TurnStarted(at))
                }
                Some("assistant") => {
                    let calls = message["tool_calls"].as_array();
                    for call in calls.into_iter().flatten() {
                        let arguments = &call["arguments"];
                        let parsed = arguments
                            .as_str()
                            .and_then(|text| serde_json::from_str::<Value>(text).ok());
                        self.call(
                            call["id"].as_str().unwrap_or_default(),
                            call["name"].as_str().unwrap_or_default(),
                            parsed.as_ref().unwrap_or(arguments),
                            at,
                            out,
                        );
                    }
                    if calls.is_none_or(Vec::is_empty) {
                        out.push(Activity::TurnEnded(at));
                    }
                }
                Some("tool") => {
                    // Devin stores whole seconds, so the call may have ended up to one later.
                    let call = message["tool_call_id"].as_str().unwrap_or_default();
                    self.finish(call, at + Duration::seconds(1), out);
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Cursor stores messages without times, so a call spans the polls around it.
    fn poll_cursor(&mut self, db: &Path, out: &mut Vec<Activity>) -> Result<(), String> {
        let rows = rows_after(
            db,
            "SELECT rowid, data FROM blobs WHERE rowid > ?1 ORDER BY rowid",
            params![self.position as i64],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )?;
        let now = Utc::now();
        for (row, data) in rows {
            self.position = row as u64;
            let Ok(message) = serde_json::from_slice::<Value>(&data) else {
                continue;
            };
            let parts = message["content"].as_array();
            match message["role"].as_str() {
                Some("user") => {
                    if let Some(text) = parts.into_iter().flatten().find_map(|p| p["text"].as_str())
                    {
                        self.set_goal(text)
                    }
                    out.push(Activity::TurnStarted(self.polled))
                }
                Some("assistant") => {
                    let mut calls = false;
                    for part in parts.into_iter().flatten() {
                        if !matches!(part["type"].as_str(), Some("tool-call" | "tool_use")) {
                            continue;
                        }
                        calls = true;
                        let field =
                            |names: [&str; 2]| names.into_iter().find_map(|name| part.get(name));
                        let text = |names| field(names).and_then(Value::as_str).unwrap_or("");
                        self.call(
                            text(["toolCallId", "id"]),
                            text(["toolName", "name"]),
                            field(["args", "input"]).unwrap_or(&Value::Null),
                            self.polled,
                            out,
                        );
                    }
                    if !calls {
                        out.push(Activity::TurnEnded(now));
                    }
                }
                Some("tool") => {
                    for part in parts.into_iter().flatten() {
                        self.finish(part["toolCallId"].as_str().unwrap_or_default(), now, out);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn set_goal(&mut self, text: &str) {
        self.goal = text
            .lines()
            .map(str::trim)
            .find(|s| !s.is_empty())
            .map(|s| s.chars().take(240).collect());
        self.plan.clear();
    }
    fn call(
        &mut self,
        id: &str,
        name: &str,
        input: &Value,
        at: DateTime<Utc>,
        out: &mut Vec<Activity>,
    ) {
        if matches!(name, "update_plan" | "TodoWrite") {
            self.plan = input["plan"]
                .as_array()
                .or_else(|| input["todos"].as_array())
                .into_iter()
                .flatten()
                .filter(|item| item["status"] != "completed")
                .filter_map(|item| item["step"].as_str().or_else(|| item["content"].as_str()))
                .take(8)
                .map(|s| s.chars().take(180).collect())
                .collect();
        }
        self.running.insert(id.to_owned(), at);
        for (path, access) in touched_paths(name, input) {
            out.push(Activity::Touched(Touch {
                call: id.to_owned(),
                path: self.cwd.join(path),
                access,
                via: Via::Direct,
                started: at,
                finished: None,
            }));
        }
    }

    fn finish(&mut self, id: &str, at: DateTime<Utc>, out: &mut Vec<Activity>) {
        self.running.remove(id);
        out.push(Activity::Finished {
            call: id.to_owned(),
            at,
        });
    }
}

fn timestamp(entry: &Value) -> Option<DateTime<Utc>> {
    entry["timestamp"].as_str()?.parse().ok()
}

/// The files a tool call names, from its arguments or from the patch it carries.
fn touched_paths(name: &str, input: &Value) -> Vec<(String, Access)> {
    let patch = [&input["input"], &input["patch"], &input["command"], input]
        .into_iter()
        .find_map(|value| match value {
            Value::String(text) => Some(text.as_str()),
            // `["apply_patch", "*** Begin Patch…"]`
            Value::Array(parts) => parts.last().and_then(Value::as_str),
            _ => None,
        })
        .filter(|text| text.contains("*** Begin Patch"));
    if let Some(patch) = patch {
        return patch
            .lines()
            .filter_map(|line| {
                ["Add File", "Update File", "Delete File", "Move to"]
                    .iter()
                    .find_map(|verb| line.strip_prefix("*** ")?.strip_prefix(verb))
                    .and_then(|rest| rest.strip_prefix(": "))
            })
            .map(|path| (path.trim().to_owned(), Access::Write))
            .collect();
    }
    let access = match tool_kind(name) {
        ToolKind::Edit | ToolKind::Delete | ToolKind::Move => Access::Write,
        ToolKind::Read => Access::Read,
        _ => return Vec::new(),
    };
    [
        "file_path",
        "filePath",
        "path",
        "notebook_path",
        "target_file",
    ]
    .iter()
    .find_map(|key| input[*key].as_str())
    .map(|path| vec![(path.to_owned(), access)])
    .unwrap_or_default()
}

fn open(db: &Path) -> rusqlite::Result<Connection> {
    let connection = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(std::time::Duration::from_secs(2))?;
    Ok(connection)
}

fn last_row(db: &Path, table: &str, column: &str, session: Option<&str>) -> i64 {
    let filter = session.map_or("", |_| " WHERE session_id = ?1");
    let sql = format!("SELECT COALESCE(MAX({column}), 0) FROM {table}{filter}");
    open(db)
        .and_then(|connection| match session {
            Some(id) => connection.query_row(&sql, params![id], |row| row.get(0)),
            None => connection.query_row(&sql, [], |row| row.get(0)),
        })
        .unwrap_or(0)
}

fn rows_after<T>(
    db: &Path,
    sql: &str,
    arguments: impl rusqlite::Params,
    read: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>, String> {
    let rows = || -> rusqlite::Result<Vec<T>> {
        let connection = open(db)?;
        let mut statement = connection.prepare(sql)?;
        statement.query_map(arguments, read)?.collect()
    };
    rows().map_err(|error| format!("{}: {error}", db.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn at(text: &str) -> DateTime<Utc> {
        text.parse().unwrap()
    }

    fn append(path: &Path, lines: &[&str]) {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        for line in lines {
            writeln!(file, "{line}").unwrap();
        }
    }

    fn write(
        call: &str,
        path: PathBuf,
        via: Via,
        started: &str,
        finished: Option<&str>,
    ) -> Activity {
        Activity::Touched(Touch {
            call: call.into(),
            path,
            access: Access::Write,
            via,
            started: at(started),
            finished: finished.map(at),
        })
    }

    #[test]
    fn claude_edits_and_shell_changes_carry_paths_and_times() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("s.jsonl");
        let cwd = dir.path().join("repo");
        append(
            &log,
            &[
                r#"{"type":"user","timestamp":"2026-12-21T10:00:00Z","message":{"content":"fix it"}}"#,
                r#"{"type":"assistant","timestamp":"2026-12-21T10:00:01Z","message":{"stop_reason":"tool_use","content":[{"type":"tool_use","id":"t1","name":"Edit","input":{"file_path":"src/a.rs"}},{"type":"tool_use","id":"t2","name":"Bash","input":{"command":"cargo fmt"}}]}}"#,
            ],
        );
        let mut follower = Follower::recent(Source::Claude(log.clone()), cwd.clone());
        assert_eq!(
            follower.poll().unwrap(),
            [
                Activity::TurnStarted(at("2026-12-21T10:00:00Z")),
                write(
                    "t1",
                    cwd.join("src/a.rs"),
                    Via::Direct,
                    "2026-12-21T10:00:01Z",
                    None
                ),
            ]
        );

        append(
            &log,
            &[
                r#"{"type":"user","timestamp":"2026-12-21T10:00:05Z","message":{"content":[{"type":"tool_result","tool_use_id":"t2","content":"ok"}]},"toolUseResult":{"bashEditDiff":{"files":[{"filePath":"src/b.rs","hunks":[]}],"changedFiles":["src/b.rs"]}}}"#,
                r#"{"type":"assistant","timestamp":"2026-12-21T10:00:06Z","message":{"stop_reason":"end_turn","content":[{"type":"text","text":"done"}]}}"#,
            ],
        );
        assert_eq!(
            follower.poll().unwrap(),
            [
                write(
                    "t2",
                    cwd.join("src/b.rs"),
                    Via::Shell,
                    "2026-12-21T10:00:01Z",
                    Some("2026-12-21T10:00:05Z")
                ),
                Activity::Finished {
                    call: "t2".into(),
                    at: at("2026-12-21T10:00:05Z")
                },
                Activity::TurnEnded(at("2026-12-21T10:00:06Z")),
            ]
        );
        assert_eq!(follower.poll().unwrap(), []);
    }

    #[test]
    fn a_half_written_record_waits_for_the_next_poll() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("s.jsonl");
        let record =
            r#"{"type":"user","timestamp":"2026-12-21T10:00:00Z","message":{"content":"hi"}}"#;
        std::fs::write(&log, &record[..40]).unwrap();
        let mut follower = Follower::recent(Source::Claude(log.clone()), dir.path().into());
        assert_eq!(follower.poll().unwrap(), []);
        std::fs::write(&log, format!("{record}\n")).unwrap();
        assert_eq!(
            follower.poll().unwrap(),
            [Activity::TurnStarted(at("2026-12-21T10:00:00Z"))]
        );
        let mut resumed =
            Follower::resume(Source::Claude(log), dir.path().into(), follower.position());
        assert_eq!(resumed.poll().unwrap(), []);
    }

    #[test]
    fn codex_file_changes_and_patches_carry_paths() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("rollout-1.jsonl");
        let cwd = dir.path().join("repo");
        append(
            &log,
            &[
                r#"{"type":"event_msg","timestamp":"2026-12-21T10:00:00Z","payload":{"type":"task_started"}}"#,
                r#"{"type":"response_item","timestamp":"2026-12-21T10:00:01Z","payload":{"type":"custom_tool_call","call_id":"c1","name":"apply_patch","input":"*** Begin Patch\n*** Update File: src/a.rs\n*** Move to: src/b.rs\n@@\n-x\n+y\n*** End Patch"}}"#,
                r#"{"type":"response_item","timestamp":"2026-12-21T10:00:02Z","payload":{"type":"custom_tool_call_output","call_id":"c1","output":"ok"}}"#,
                r#"{"type":"event_msg","timestamp":"2026-12-21T10:00:04Z","payload":{"type":"item_completed","started_at_ms":1797847203000,"completed_at_ms":1797847204000,"item":{"type":"FileChange","id":"f1","status":"completed","changes":{"src/c.rs":{"type":"update","move_path":null}}}}}"#,
                r#"{"type":"event_msg","timestamp":"2026-12-21T10:00:05Z","payload":{"type":"task_complete"}}"#,
            ],
        );
        let started = DateTime::from_timestamp_millis(1797847203000)
            .unwrap()
            .to_rfc3339();
        let finished = DateTime::from_timestamp_millis(1797847204000)
            .unwrap()
            .to_rfc3339();
        assert_eq!(
            Follower::recent(Source::Codex(log), cwd.clone())
                .poll()
                .unwrap(),
            [
                Activity::TurnStarted(at("2026-12-21T10:00:00Z")),
                write(
                    "c1",
                    cwd.join("src/a.rs"),
                    Via::Direct,
                    "2026-12-21T10:00:01Z",
                    None
                ),
                write(
                    "c1",
                    cwd.join("src/b.rs"),
                    Via::Direct,
                    "2026-12-21T10:00:01Z",
                    None
                ),
                Activity::Finished {
                    call: "c1".into(),
                    at: at("2026-12-21T10:00:02Z")
                },
                write(
                    "f1",
                    cwd.join("src/c.rs"),
                    Via::Direct,
                    &started,
                    Some(&finished)
                ),
                Activity::TurnEnded(at("2026-12-21T10:00:05Z")),
            ]
        );
    }

    #[test]
    fn devin_and_cursor_stores_report_written_files() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("repo");
        let devin = dir.path().join("sessions.db");
        Connection::open(&devin)
            .unwrap()
            .execute_batch(
                r#"CREATE TABLE message_nodes (row_id INTEGER PRIMARY KEY, session_id TEXT, chat_message TEXT, created_at INTEGER);
                INSERT INTO message_nodes VALUES (1, 'fox', '{"role":"user","content":"go"}', 1797847200);
                INSERT INTO message_nodes VALUES (2, 'fox', '{"role":"assistant","tool_calls":[{"id":"d1","name":"write","arguments":{"file_path":"a.txt","content":"x"}}]}', 1797847201);
                INSERT INTO message_nodes VALUES (3, 'owl', '{"role":"assistant","tool_calls":[{"id":"d2","name":"write","arguments":{"file_path":"other.txt"}}]}', 1797847201);"#,
            )
            .unwrap();
        let source = Source::Devin {
            db: devin,
            id: "fox".into(),
        };
        let activity = Follower::recent(source, cwd.clone()).poll().unwrap();
        assert_eq!(activity.len(), 2);
        assert!(matches!(&activity[1], Activity::Touched(touch)
            if touch.path == cwd.join("a.txt") && touch.access == Access::Write));

        let cursor = dir.path().join("store.db");
        Connection::open(&cursor)
            .unwrap()
            .execute_batch(
                r#"CREATE TABLE blobs (id TEXT PRIMARY KEY, data BLOB);
                INSERT INTO blobs VALUES ('1', CAST('{"role":"assistant","content":[{"type":"tool-call","toolCallId":"k1","toolName":"Read","args":{"path":"b.txt"}}]}' AS BLOB));"#,
            )
            .unwrap();
        let source = Source::Cursor {
            db: cursor,
            id: "x".into(),
        };
        let activity = Follower::recent(source, cwd.clone()).poll().unwrap();
        assert!(matches!(&activity[..], [Activity::Touched(touch)]
            if touch.path == cwd.join("b.txt") && touch.access == Access::Read));
    }

    #[test]
    fn origin_names_the_program_that_started_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("c.jsonl");
        append(
            &claude,
            &[
                r#"{"type":"mode"}"#,
                r#"{"type":"user","entrypoint":"t3-code"}"#,
            ],
        );
        assert_eq!(
            session_origin(&Source::Claude(claude)).program.as_deref(),
            Some("t3-code")
        );
        let codex = dir.path().join("rollout.jsonl");
        append(
            &codex,
            &[r#"{"type":"session_meta","payload":{"originator":"T3 Code"}}"#],
        );
        let main = session_origin(&Source::Codex(codex));
        assert_eq!(main.program.as_deref(), Some("T3 Code"));
        assert!(!main.is_subagent);
        let child = dir.path().join("child.jsonl");
        append(
            &child,
            &[r#"{"type":"session_meta","payload":{"source":{"subagent":{"thread_spawn":{}}}}}"#],
        );
        assert!(session_origin(&Source::Codex(child)).is_subagent);
    }
}

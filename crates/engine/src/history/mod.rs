mod claude;
mod codex;
mod devin;

use chrono::{DateTime, Utc};
use hl_core::{
    AccountId, AccountSlot, AgentEvent, ProjectId, ProviderId, SessionId, StopReason, ToolCall,
    ToolCallId, ToolContent, ToolKind, ToolStatus, ToolUpdate,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::thread;

const PER_STORE: usize = 200;
const MAX_EVENTS: usize = 1200;
const MAX_OUTPUT: usize = 4000;
const HEADER_BYTES: u64 = 2 * 1024 * 1024;
#[cfg(not(test))]
const LOAD_TAIL_BYTES: u64 = 64 * 1024 * 1024;
#[cfg(test)]
const LOAD_TAIL_BYTES: u64 = 512 * 1024;
const LOAD_TAIL_RECORDS: usize = MAX_EVENTS + MAX_EVENTS / 2;
#[cfg(not(test))]
const TAIL_CHUNK: usize = 256 * 1024;
#[cfg(test)]
const TAIL_CHUNK: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountRef {
    pub id: AccountId,
    pub provider: ProviderId,
    pub slug: String,
}

impl AccountRef {
    pub fn from_slot(slot: AccountSlot) -> Self {
        Self {
            id: slot.id(),
            provider: slot.provider(),
            slug: slot.slug().to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub account: AccountRef,
    pub native_id: String,
    pub title: String,
    pub cwd: PathBuf,
    pub updated_at: DateTime<Utc>,
    pub source: Source,
}

impl Found {
    pub fn session_id(&self) -> SessionId {
        session_id(&self.account.slug, &self.native_id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Codex(PathBuf),
    Claude(PathBuf),
    Devin { db: PathBuf, id: String },
}

#[derive(Clone, Debug, Default)]
pub struct Stores {
    pub codex: Vec<(AccountRef, PathBuf)>,
    pub claude: Vec<(AccountRef, PathBuf)>,
    pub devin: Option<(AccountRef, PathBuf)>,
}

impl Stores {
    pub fn default_devin_db() -> Option<PathBuf> {
        dirs::data_dir()
            .map(|data| data.join("devin").join("cli").join("sessions.db"))
            .filter(|path| path.is_file())
    }
}

pub fn session_id(slug: &str, native: &str) -> SessionId {
    SessionId::from_u128(hash(&format!("session:{slug}:{native}")))
}

pub fn project_id(cwd: &Path) -> ProjectId {
    ProjectId::from_u128(hash(&format!("project:{}", normalize(cwd))))
}

fn normalize(path: &Path) -> String {
    let text = path.to_string_lossy();
    let text = text.trim_end_matches(['/', '\\']);
    if cfg!(windows) {
        text.replace('/', "\\").to_lowercase()
    } else {
        text.to_owned()
    }
}

fn hash(text: &str) -> u128 {
    let digest = Sha256::digest(text.as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    u128::from_be_bytes(bytes)
}

fn parallel_filter_map<T, U>(items: &[T], filter: impl Fn(&T) -> Option<U> + Sync) -> Vec<U>
where
    T: Sync,
    U: Send,
{
    if items.len() < 8 {
        return items.iter().filter_map(filter).collect();
    }
    let threads = std::thread::available_parallelism()
        .map_or(1, |count| count.get())
        .min(8)
        .min(items.len());
    if threads == 1 {
        return items.iter().filter_map(filter).collect();
    }
    let chunk_size = items.len().div_ceil(threads);
    thread::scope(|scope| {
        let jobs: Vec<_> = items
            .chunks(chunk_size)
            .map(|chunk| {
                let filter = &filter;
                scope.spawn(move || chunk.iter().filter_map(filter).collect::<Vec<_>>())
            })
            .collect();
        jobs.into_iter()
            .flat_map(|job| job.join().unwrap())
            .collect()
    })
}

pub fn scan(stores: &Stores) -> Vec<Found> {
    let mut found = Vec::new();
    for (account, home) in &stores.codex {
        found.extend(codex::scan(account, home, PER_STORE));
    }
    for (account, home) in &stores.claude {
        found.extend(claude::scan(account, home, PER_STORE));
    }
    if let Some((account, db)) = &stores.devin {
        found.extend(devin::scan(account, db, PER_STORE));
    }
    found
}

pub fn load(source: &Source) -> Result<Vec<AgentEvent>, String> {
    let builder = match source {
        Source::Codex(path) => codex::load(path)?,
        Source::Claude(path) => claude::load(path)?,
        Source::Devin { db, id } => devin::load(db, id)?,
    };
    Ok(builder.finish())
}

pub fn turn_ids(source: &Source) -> Result<(Vec<String>, usize), String> {
    match source {
        Source::Codex(path) => codex::turn_ids(path),
        Source::Claude(_) | Source::Devin { .. } => Ok((Vec::new(), 0)),
    }
}

pub fn truncate(events: &[AgentEvent], turn: usize) -> Vec<AgentEvent> {
    let mut seen = 0;
    let mut end = events.len();
    for (index, event) in events.iter().enumerate() {
        if matches!(event, AgentEvent::UserMessage(_)) {
            if seen == turn {
                end = index;
                break;
            }
            seen += 1;
        }
    }
    events[..end].to_vec()
}

fn modified(path: &Path) -> Option<DateTime<Utc>> {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .map(DateTime::<Utc>::from)
}

fn lines(
    path: &Path,
    markers: &'static [&'static str],
) -> Result<impl Iterator<Item = Value>, String> {
    let file = std::fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    Ok(std::iter::from_fn(move || {
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(count) if count > 0 => {}
                _ => return None,
            }
            if markers.iter().any(|marker| line.contains(marker))
                && let Ok(entry) = serde_json::from_str(&line)
            {
                return Some(entry);
            }
        }
    }))
}

fn tail_record(bytes: &[u8], markers: &'static [&'static str]) -> Option<Value> {
    if markers
        .iter()
        .any(|marker| memchr::memmem::find(bytes, marker.as_bytes()).is_some())
    {
        serde_json::from_str(&String::from_utf8_lossy(bytes)).ok()
    } else {
        None
    }
}

fn tail_values(
    path: &Path,
    markers: &'static [&'static str],
) -> Result<Option<Vec<Value>>, String> {
    let mut file =
        std::fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let length = file
        .metadata()
        .map_err(|error| format!("{}: {error}", path.display()))?
        .len();
    if length <= TAIL_CHUNK as u64 {
        return Ok(None);
    }
    let mut position = length;
    let mut fragments: Vec<Vec<u8>> = Vec::new();
    let mut records = Vec::new();
    let mut scanned = 0u64;
    'chunks: while position > 0 && scanned < LOAD_TAIL_BYTES && records.len() < LOAD_TAIL_RECORDS {
        let size = position.min(TAIL_CHUNK as u64) as usize;
        position -= size as u64;
        scanned += size as u64;
        let mut chunk = vec![0; size];
        file.seek(SeekFrom::Start(position))
            .and_then(|_| file.read_exact(&mut chunk))
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let mut cursor = chunk.len();
        while let Some(newline) = memchr::memrchr(b'\n', &chunk[..cursor]) {
            let suffix = &chunk[newline + 1..cursor];
            if !suffix.is_empty() || !fragments.is_empty() {
                let line;
                let bytes = if fragments.is_empty() {
                    suffix
                } else {
                    let mut assembled = Vec::with_capacity(
                        suffix.len() + fragments.iter().map(Vec::len).sum::<usize>(),
                    );
                    assembled.extend_from_slice(suffix);
                    for fragment in &fragments {
                        assembled.extend_from_slice(fragment);
                    }
                    line = assembled;
                    &line
                };
                if let Some(value) = tail_record(bytes, markers) {
                    records.push(value);
                }
                fragments.clear();
                if records.len() >= LOAD_TAIL_RECORDS {
                    break 'chunks;
                }
            }
            cursor = newline;
        }
        if cursor > 0 {
            fragments.insert(0, chunk[..cursor].to_vec());
        }
    }
    if position == 0 && !fragments.is_empty() {
        let line = fragments.iter().fold(
            Vec::with_capacity(fragments.iter().map(Vec::len).sum()),
            |mut line, fragment| {
                line.extend_from_slice(fragment);
                line
            },
        );
        if let Some(value) = tail_record(&line, markers) {
            records.push(value);
        }
    }
    if records.is_empty() {
        return Ok(Some(Vec::new()));
    }
    records.reverse();
    Ok(Some(records))
}

fn scan_header(path: &Path, mut inspect: impl FnMut(&str) -> bool) {
    let Ok(file) = std::fs::File::open(path) else {
        return;
    };
    let mut reader = BufReader::new(file.take(HEADER_BYTES));
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) if inspect(&line) => {}
            Ok(_) => break,
        }
    }
}

fn title_from(text: &str) -> Option<String> {
    let text = user_text(text)?;
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    Some(clip(line, 80))
}

fn clip(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

fn user_text(text: &str) -> Option<String> {
    if let Some(start) = text.find("<user_request>") {
        let inner = &text[start + "<user_request>".len()..];
        let inner = inner
            .split("</user_request>")
            .next()
            .unwrap_or(inner)
            .trim();
        return (!inner.is_empty()).then(|| inner.to_owned());
    }
    let mut rest = text.trim();
    while let Some(tag) = rest
        .strip_prefix('<')
        .and_then(|tail| tail.split(['>', ' ', '\n']).next())
        .filter(|tag| {
            !tag.is_empty()
                && tag
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        })
    {
        let close = format!("</{tag}>");
        let end = rest.find(&close)?;
        rest = rest[end + close.len()..].trim_start();
    }
    let rest = rest.trim();
    if rest.is_empty() || rest.starts_with("# AGENTS.md instructions") {
        return None;
    }
    Some(rest.to_owned())
}

fn text_of(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| match part {
                Value::String(text) => Some(text.as_str()),
                _ => part["text"].as_str(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn tool_kind(name: &str) -> ToolKind {
    let name = name.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| name.contains(word));
    if has(&["edit", "write", "patch", "replace", "create"]) {
        ToolKind::Edit
    } else if has(&["read", "view", "open"]) {
        ToolKind::Read
    } else if has(&["grep", "search", "glob", "find", "list"]) {
        ToolKind::Search
    } else if has(&["exec", "shell", "bash", "command", "run", "terminal"]) {
        ToolKind::Execute
    } else if has(&["fetch", "web", "http"]) {
        ToolKind::Fetch
    } else {
        ToolKind::Other
    }
}

fn tool_title(name: &str, input: &Value) -> String {
    let input = match input {
        Value::String(text) => serde_json::from_str(text).unwrap_or_else(|_| input.clone()),
        other => other.clone(),
    };
    let detail = [
        "command",
        "cmd",
        "file_path",
        "path",
        "pattern",
        "query",
        "url",
        "skill",
    ]
    .iter()
    .find_map(|key| match &input[*key] {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => Some(
            parts
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" "),
        ),
        _ => None,
    })
    .or_else(|| input.as_str().map(str::to_owned));
    let line = detail.as_deref().and_then(|detail| {
        detail
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with("//") && !line.starts_with('#'))
    });
    let title = match line {
        Some(line) => format!("{name}  {line}"),
        None => name.to_owned(),
    };
    clip(&title, 140)
}

#[derive(Default)]
struct Builder {
    events: Vec<AgentEvent>,
    open_turn: bool,
}

impl Builder {
    fn enough(&self) -> bool {
        self.events.len() > MAX_EVENTS
            && self
                .events
                .iter()
                .any(|event| matches!(event, AgentEvent::UserMessage(_)))
    }

    fn user(&mut self, text: &str) {
        let Some(text) = user_text(text) else {
            return;
        };
        if self.open_turn {
            self.events.push(AgentEvent::TurnEnded(StopReason::EndTurn));
        }
        self.events.push(AgentEvent::UserMessage(text));
        self.open_turn = true;
    }

    fn assistant(&mut self, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let text = if matches!(self.events.last(), Some(AgentEvent::TextDelta(_))) {
            format!("\n\n{text}")
        } else {
            text.to_owned()
        };
        self.events.push(AgentEvent::TextDelta(text));
    }

    fn thought(&mut self, text: &str) {
        let text = text.replace("**", "");
        let text = text.trim();
        if !text.is_empty() {
            self.events
                .push(AgentEvent::ThoughtDelta(clip(text, MAX_OUTPUT)));
        }
    }

    fn tool(&mut self, id: &str, name: &str, input: &Value) {
        self.events.push(AgentEvent::ToolCall(ToolCall {
            id: ToolCallId::new(id),
            kind: tool_kind(name),
            title: tool_title(name, input),
            status: ToolStatus::Completed,
            content: Vec::new(),
        }));
    }

    fn output(&mut self, id: &str, output: &str) {
        let output = output.trim();
        if output.is_empty() {
            return;
        }
        self.events.push(AgentEvent::ToolUpdate(ToolUpdate {
            id: ToolCallId::new(id),
            status: None,
            title: None,
            content: Some(vec![ToolContent::Text(clip(output, MAX_OUTPUT))]),
        }));
    }

    fn finish(mut self) -> Vec<AgentEvent> {
        if self.open_turn {
            self.events.push(AgentEvent::TurnEnded(StopReason::EndTurn));
        }
        if self.events.len() > MAX_EVENTS {
            let from = self.events.len() - MAX_EVENTS;
            let start = self.events[from..]
                .iter()
                .position(|event| matches!(event, AgentEvent::UserMessage(_)))
                .map_or(from, |offset| from + offset);
            self.events.drain(..start);
        }
        self.events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tail_without_a_turn_start_is_not_enough() {
        let mut builder = Builder::default();
        for _ in 0..=MAX_EVENTS {
            builder.assistant("answer");
        }
        assert!(!builder.enough());
        builder.user("question");
        assert!(builder.enough());
    }

    #[test]
    fn injected_context_is_not_a_user_message() {
        assert_eq!(
            user_text("<environment_context>\n  <cwd>x</cwd>\n</environment_context>"),
            None
        );
        assert_eq!(
            user_text("# AGENTS.md instructions for C:\\code\n\n<INSTRUCTIONS>"),
            None
        );
        assert_eq!(
            user_text(
                "<t3_code_instructions>mode</t3_code_instructions>\n<user_request>\nfix the bug\n</user_request>"
            ),
            Some("fix the bug".into())
        );
        assert_eq!(
            user_text("<command-name>/clear</command-name>\n  add retry"),
            Some("add retry".into())
        );
        assert_eq!(
            user_text("plain <b>question</b>"),
            Some("plain <b>question</b>".into())
        );
    }

    #[test]
    fn parallel_scans_preserve_the_recency_order() {
        let dir = tempfile::tempdir().unwrap();
        let day = dir.path().join("sessions/2026/01/01");
        std::fs::create_dir_all(&day).unwrap();
        for index in 0..12 {
            std::fs::write(
                day.join(format!("rollout-2026-01-01T00-00-{index:02}.jsonl")),
                format!(
                    "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"s{index}\",\"cwd\":\"/code/api\"}}}}\n{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":\"question {index}\"}}}}"
                ),
            )
            .unwrap();
        }
        let stores = Stores {
            codex: vec![(
                AccountRef::from_slot(AccountSlot::CodexMain),
                dir.path().to_path_buf(),
            )],
            claude: Vec::new(),
            devin: None,
        };
        let found = scan(&stores);
        assert_eq!(found.len(), 12);
        assert_eq!(found[0].native_id, "s11");
        assert_eq!(found[11].native_id, "s0");
    }

    #[test]
    fn tail_values_reads_complete_records_backwards_in_file_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.jsonl");
        let mut lines = Vec::new();
        for index in 0..30 {
            lines.push(format!("{{\"marker\":\"yes\",\"index\":{index}}}"));
        }
        std::fs::write(&path, format!("{}\n", lines.join("\n"))).unwrap();
        let values = tail_values(&path, &["\"marker\""]).unwrap().unwrap();
        let indexes: Vec<_> = values.iter().map(|value| value["index"].as_u64()).collect();
        assert_eq!(indexes, (0..30).map(Some).collect::<Vec<_>>());
    }

    #[test]
    fn tail_values_crosses_a_long_record_without_losing_later_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.jsonl");
        let long_record = format!("{{\"noise\":\"{}\"}}", "x".repeat(10_000));
        let text = format!(
            "{{\"marker\":\"yes\",\"index\":1}}\n{long_record}\n{{\"marker\":\"yes\",\"index\":2}}\n"
        );
        std::fs::write(&path, text).unwrap();
        let values = tail_values(&path, &["\"marker\""]).unwrap().unwrap();
        let indexes: Vec<_> = values.iter().map(|value| value["index"].as_u64()).collect();
        assert_eq!(indexes, [Some(1), Some(2)]);
    }

    #[test]
    fn ids_are_stable_and_scoped_to_the_account() {
        use hl_core::AccountSlot;
        assert_eq!(
            session_id(AccountSlot::CodexMain.slug(), "abc"),
            session_id(AccountSlot::CodexMain.slug(), "abc")
        );
        assert_ne!(
            session_id(AccountSlot::CodexMain.slug(), "abc"),
            session_id(AccountSlot::CodexAlt.slug(), "abc")
        );
        if cfg!(windows) {
            assert_eq!(
                project_id(Path::new("C:\\Code\\Api\\")),
                project_id(Path::new("c:/code/api"))
            );
        }
    }

    #[test]
    fn the_header_stops_before_a_line_that_is_not_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.jsonl");
        std::fs::write(&path, b"first\r\nsecond\n\xffbad\nafter\n").unwrap();
        let mut seen = Vec::new();
        scan_header(&path, |line| {
            seen.push(line.trim_end().to_owned());
            true
        });
        assert_eq!(seen, ["first", "second"]);
    }

    #[test]
    fn the_header_keeps_a_valid_record_that_reaches_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.jsonl");
        let prefix = "{\"cwd\":\"";
        let suffix = "\"}";
        let padding = "x".repeat(HEADER_BYTES as usize - prefix.len() - suffix.len());
        let record = format!("{prefix}{padding}{suffix}");
        assert_eq!(record.len(), HEADER_BYTES as usize);
        std::fs::write(&path, record).unwrap();
        let mut length = 0;
        scan_header(&path, |line| {
            length += line.len();
            true
        });
        assert_eq!(length, HEADER_BYTES as usize);
    }

    #[test]
    fn a_long_history_keeps_the_latest_turns_from_a_user_message() {
        let mut builder = Builder::default();
        for turn in 0..1000 {
            builder.user(&format!("question {turn}"));
            builder.assistant("answer");
        }
        let events = builder.finish();
        assert!(events.len() <= MAX_EVENTS);
        assert!(matches!(&events[0], AgentEvent::UserMessage(text) if text == "question 600"));
        assert!(matches!(events.last(), Some(AgentEvent::TurnEnded(_))));
    }
}

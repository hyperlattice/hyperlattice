use super::{
    Builder, Found, HeaderScanCache, OutputText, SessionFile, SessionLogs, Source, ToolDetail,
    lines, parallel_filter_map, scan_header, tail_values, text_of, title_from, user_text,
};
use serde::de::{Deserialize, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

pub(super) fn files(home: &Path) -> Vec<SessionFile> {
    let mut paths = Vec::new();
    newest_rollouts(&home.join("sessions"), 0, &mut paths);
    // Rollout names include the start time. Only the selected ones need a stat.
    super::keep_recent(&mut paths, |a, b| {
        b.file_name().cmp(&a.file_name()).then_with(|| a.cmp(b))
    });
    super::fingerprint_logs(paths)
}

/// Rollouts are in folders for their year, month and day. The older folders are not read once
/// the newer ones hold enough rollouts.
fn newest_rollouts(dir: &Path, depth: usize, paths: &mut Vec<PathBuf>) {
    let mut dated = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let is_dir = entry.file_type().map_or_else(
            |_| path.is_dir(),
            |kind| kind.is_dir() || (kind.is_symlink() && path.is_dir()),
        );
        if !is_dir {
            if name.starts_with("rollout-") && name.ends_with(".jsonl") {
                paths.push(path);
            }
        } else if depth < 4 {
            if name.bytes().all(|byte| byte.is_ascii_digit()) {
                dated.push(path);
            } else {
                newest_rollouts(&path, depth + 1, paths);
            }
        }
    }
    dated.sort_unstable_by(|a, b| b.cmp(a));
    let undated = paths.len();
    for folder in dated {
        if paths.len() - undated >= super::PER_STORE {
            break;
        }
        newest_rollouts(&folder, depth + 1, paths);
    }
}

pub(super) fn scan(logs: &SessionLogs<'_>, cache: Option<&HeaderScanCache>) -> Vec<Found> {
    let names = thread_names(logs.home);
    parallel_filter_map(&logs.files, |(fingerprint, path)| {
        let fingerprint = *fingerprint;
        let (id, cwd, first) = cache
            .and_then(|cache| cache.codex(path, fingerprint))
            .or_else(|| {
                let parsed = header(path)?;
                if let Some(cache) = cache {
                    cache.insert_codex(
                        path,
                        fingerprint,
                        &parsed.0,
                        &parsed.1,
                        parsed.2.as_deref(),
                    );
                }
                Some(parsed)
            })?;
        Some(Found {
            account: logs.account.clone(),
            title: names
                .get(&id)
                .cloned()
                .or(first)
                .unwrap_or_else(|| "Codex session".into()),
            native_id: id,
            cwd,
            updated_at: fingerprint.time(),
            source: Source::Codex(path.clone()),
        })
    })
}

#[derive(serde::Deserialize)]
struct ThreadNameEntry {
    id: Option<String>,
    thread_name: Option<String>,
}

#[derive(serde::Deserialize)]
struct HeaderEntry {
    #[serde(rename = "type")]
    kind: Option<String>,
    id: Option<String>,
    payload: Option<HeaderPayload>,
}

#[derive(serde::Deserialize)]
struct HeaderPayload {
    #[serde(rename = "type")]
    kind: Option<String>,
    id: Option<String>,
    cwd: Option<String>,
    role: Option<String>,
    content: Option<Value>,
}

fn thread_names(home: &Path) -> HashMap<String, String> {
    let mut names = HashMap::new();
    scan_header(&home.join("session_index.jsonl"), |line| {
        if let Ok(entry) = sonic_rs::from_slice::<ThreadNameEntry>(line.as_bytes())
            && let Some(name) = entry.thread_name.as_deref().and_then(title_from)
            && let Some(id) = entry.id
        {
            names.insert(id, name);
        }
        true
    });
    names
}

fn header(path: &Path) -> Option<(String, PathBuf, Option<String>)> {
    let mut id = None;
    let mut cwd = None;
    let mut title = None;
    let mut read = 0;
    scan_header(path, |line| {
        read += 1;
        let relevant = line.contains("\"session_meta\"")
            || (cwd.is_none() && line.contains("\"turn_context\""))
            || (title.is_none() && line.contains("\"response_item\"") && line.contains("\"user\""))
            || (id.is_none() && !line.contains("\"type\""));
        if relevant && let Ok(entry) = sonic_rs::from_slice::<HeaderEntry>(line.as_bytes()) {
            match entry.kind.as_deref() {
                Some("session_meta") => {
                    if let Some(payload) = entry.payload {
                        id = payload.id;
                        cwd = payload.cwd.map(PathBuf::from);
                    }
                }
                None if id.is_none() => id = entry.id,
                Some("turn_context") if cwd.is_none() => {
                    cwd = entry.payload.and_then(|p| p.cwd).map(PathBuf::from);
                }
                Some("response_item") if title.is_none() => {
                    if let Some(payload) = entry.payload
                        && payload.kind.as_deref() == Some("message")
                        && payload.role.as_deref() == Some("user")
                        && let Some(content) = payload.content
                    {
                        title = title_from_shell_aware_text(&text_of(&content));
                    }
                }
                _ => {}
            }
        }
        read < 400 && !(id.is_some() && cwd.is_some() && title.is_some())
    });
    Some((id?, cwd?, title))
}

fn title_from_shell_aware_text(text: &str) -> Option<String> {
    let trimmed = text.trim_start();
    let Some(shell) = trimmed.strip_prefix("<user_shell_command>") else {
        return title_from(text);
    };
    let close = "</user_shell_command>";
    let end = shell.rfind(close)?;
    let request = shell[end + close.len()..].trim();
    if request.is_empty() {
        return None;
    }
    title_from(request)
}

fn has_attachment(content: &Value) -> bool {
    content.as_array().is_some_and(|parts| {
        parts.iter().any(|part| {
            part["type"]
                .as_str()
                .is_some_and(|kind| kind != "input_text")
        })
    })
}

pub(super) fn turn_ids(path: &Path) -> Result<(Vec<String>, usize), String> {
    let mut turns = Vec::new();
    let mut user_messages = 0;
    for entry in lines::<Value>(path, &["\"turn_context\"", "\"response_item\""])? {
        if entry["type"] == "turn_context"
            && let Some(id) = entry["payload"]["turn_id"].as_str()
            && !turns.iter().any(|known| known == id)
        {
            turns.push(id.to_owned());
        }
        if entry["type"] == "response_item"
            && entry["payload"]["type"] == "message"
            && entry["payload"]["role"] == "user"
        {
            let content = &entry["payload"]["content"];
            if has_attachment(content) || user_text(&text_of(content)).is_some() {
                user_messages += 1;
            }
        }
    }
    Ok((turns, user_messages))
}

pub(super) fn load_complete(path: &Path) -> Result<Builder, String> {
    Ok(build(lines(path, &["\"response_item\""])?))
}

pub(super) fn load_light_complete(path: &Path) -> Result<Builder, String> {
    Ok(build(
        super::lines_transformed::<LightRecord>(
            path,
            &["\"response_item\""],
            super::strip_light_outputs,
        )?
        .map(|record| record.0),
    ))
}

pub(super) fn load(path: &Path) -> Result<Builder, String> {
    let markers = &["\"response_item\""];
    let len = std::fs::metadata(path)
        .map_err(|error| format!("{}: {error}", path.display()))?
        .len();
    if len > super::LOAD_TAIL_MIN_BYTES
        && let Some(values) = tail_values(path, markers, None)?
    {
        let builder = build(values);
        if !builder.events.is_empty() {
            return Ok(builder);
        }
    }
    Ok(build(lines(path, markers)?))
}

pub(super) fn load_light(path: &Path) -> Result<Builder, String> {
    let markers = &["\"response_item\""];
    let len = std::fs::metadata(path)
        .map_err(|error| format!("{}: {error}", path.display()))?
        .len();
    if len > super::LOAD_TAIL_MIN_BYTES
        && let Some(values) = tail_values(path, markers, Some(super::strip_light_outputs))?
    {
        let builder = build(values.into_iter().map(|record: LightRecord| record.0));
        if !builder.events.is_empty() {
            return Ok(builder);
        }
    }
    Ok(build(
        super::lines_transformed::<LightRecord>(path, markers, super::strip_light_outputs)?
            .map(|record| record.0),
    ))
}

pub(super) fn build(entries: impl IntoIterator<Item = Record>) -> Builder {
    build_with(entries, Builder::default())
}

fn apply_record(builder: &mut Builder, entry: Record) {
    if entry.kind.as_deref() != Some("response_item") {
        return;
    }
    let Some(item) = entry.payload else {
        return;
    };
    let call = item.call_id.as_deref().unwrap_or_default();
    match item.kind.as_deref().unwrap_or_default() {
        "message" => match item.role.as_deref() {
            Some("user") => {
                let content = &item.content;
                if user_text(&content.text).is_some() {
                    builder.user(&content.text);
                } else if content.attachment {
                    builder.user("[attachment]");
                }
            }
            Some("assistant") => builder.assistant_owned(item.content.text),
            _ => {}
        },
        "reasoning" => builder.thought_owned(item.summary.text),
        "function_call" => {
            builder.tool_detail(call, item.name.as_deref().unwrap_or("tool"), item.arguments)
        }
        "custom_tool_call" => {
            builder.tool_detail(call, item.name.as_deref().unwrap_or("tool"), item.input)
        }
        "local_shell_call" => builder.tool_detail(call, "shell", item.action),
        "web_search_call" => builder.tool_detail(call, "web search", item.action),
        "function_call_output" | "custom_tool_call_output" => {
            builder.output_clipped(call, item.output.0);
        }
        _ => {}
    }
}

fn build_with(entries: impl IntoIterator<Item = Record>, mut builder: Builder) -> Builder {
    for entry in entries {
        apply_record(&mut builder, entry);
    }
    builder
}

pub(super) fn build_since_streaming(
    path: &Path,
    options: super::StreamOptions,
    mut builder: Builder,
    mut flush: impl FnMut(hl_core::AgentEvent),
) -> Result<(Builder, u64, bool), String> {
    let markers = &["\"response_item\""];
    let mut produced = 0;
    let mut apply = |record| {
        let before = builder.events.len();
        apply_record(&mut builder, record);
        produced += builder.events.len() - before;
        builder.drain_committed(options.preserve_prefix, &mut flush);
        options.event_limit.is_none_or(|limit| produced < limit)
    };
    let (end, completed) = if options.tool_content {
        super::records_since::<Record>(
            path,
            options.start,
            options.include_unterminated_eof,
            markers,
            |_| None,
            &mut apply,
        )?
    } else {
        super::records_since::<LightRecord>(
            path,
            options.start,
            options.include_unterminated_eof,
            markers,
            super::strip_light_outputs,
            |record| apply(record.0),
        )?
    };
    Ok((builder, end, completed))
}

#[derive(Default)]
pub(super) struct Record {
    kind: Option<String>,
    payload: Option<Payload>,
}

#[derive(Default)]
struct Payload {
    kind: Option<String>,
    role: Option<String>,
    call_id: Option<String>,
    name: Option<String>,
    content: Content,
    summary: Content,
    output: OutputText,
    arguments: ToolDetail,
    input: ToolDetail,
    action: ToolDetail,
}

#[derive(Default)]
struct Content {
    text: String,
    attachment: bool,
}

#[derive(Default)]
struct Part {
    text: Option<String>,
    attachment: bool,
}

#[derive(Default)]
struct Text(Option<String>);

fn drain_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
    while seq.next_element::<IgnoredAny>()?.is_some() {}
    Ok(())
}

fn drain_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
    Ok(())
}

macro_rules! lenient {
    ($value:ty) => {
        fn visit_bool<E>(self, _: bool) -> Result<$value, E> {
            Ok(Default::default())
        }

        fn visit_i64<E>(self, _: i64) -> Result<$value, E> {
            Ok(Default::default())
        }

        fn visit_u64<E>(self, _: u64) -> Result<$value, E> {
            Ok(Default::default())
        }

        fn visit_f64<E>(self, _: f64) -> Result<$value, E> {
            Ok(Default::default())
        }

        fn visit_unit<E>(self) -> Result<$value, E> {
            Ok(Default::default())
        }
    };
}

struct TextVisitor;

impl<'de> Visitor<'de> for TextVisitor {
    type Value = Text;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("any JSON value")
    }

    lenient!(Text);

    fn visit_str<E>(self, text: &str) -> Result<Text, E> {
        Ok(Text(Some(text.to_owned())))
    }

    fn visit_string<E>(self, text: String) -> Result<Text, E> {
        Ok(Text(Some(text)))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Text, A::Error> {
        drain_seq(seq).map(|()| Text(None))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Text, A::Error> {
        drain_map(map).map(|()| Text(None))
    }
}

impl<'de> Deserialize<'de> for Text {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(TextVisitor)
    }
}

struct Key(Option<usize>);

impl<'de> Deserialize<'de> for Key {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeyVisitor;

        impl Visitor<'_> for KeyVisitor {
            type Value = Key;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an object key")
            }

            fn visit_str<E>(self, key: &str) -> Result<Key, E> {
                Ok(Key(KEYS.iter().position(|known| *known == key)))
            }
        }

        deserializer.deserialize_identifier(KeyVisitor)
    }
}

const KEYS: [&str; 12] = [
    "type",
    "payload",
    "role",
    "call_id",
    "name",
    "content",
    "summary",
    "output",
    "arguments",
    "input",
    "action",
    "text",
];

struct PartVisitor;

impl<'de> Visitor<'de> for PartVisitor {
    type Value = Part;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("any JSON value")
    }

    lenient!(Part);

    fn visit_str<E>(self, text: &str) -> Result<Part, E> {
        Ok(Part {
            text: Some(text.to_owned()),
            attachment: false,
        })
    }

    fn visit_string<E>(self, text: String) -> Result<Part, E> {
        Ok(Part {
            text: Some(text),
            attachment: false,
        })
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Part, A::Error> {
        drain_seq(seq).map(|()| Part::default())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Part, A::Error> {
        let mut part = Part::default();
        while let Some(Key(key)) = map.next_key()? {
            match key.map(|index| KEYS[index]) {
                Some("text") => part.text = map.next_value::<Text>()?.0,
                Some("type") => {
                    part.attachment = map
                        .next_value::<Text>()?
                        .0
                        .is_some_and(|kind| kind != "input_text");
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(part)
    }
}

impl<'de> Deserialize<'de> for Part {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(PartVisitor)
    }
}

struct ContentVisitor;

impl<'de> Visitor<'de> for ContentVisitor {
    type Value = Content;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("any JSON value")
    }

    lenient!(Content);

    fn visit_str<E>(self, text: &str) -> Result<Content, E> {
        Ok(Content {
            text: text.to_owned(),
            attachment: false,
        })
    }

    fn visit_string<E>(self, text: String) -> Result<Content, E> {
        Ok(Content {
            text,
            attachment: false,
        })
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Content, A::Error> {
        let mut content = Content::default();
        let mut first = true;
        while let Some(part) = seq.next_element::<Part>()? {
            content.attachment |= part.attachment;
            if let Some(text) = part.text {
                if first && content.text.is_empty() {
                    content.text = text;
                } else {
                    if !first {
                        content.text.push('\n');
                    }
                    content.text.push_str(&text);
                }
                first = false;
            }
        }
        Ok(content)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Content, A::Error> {
        drain_map(map).map(|()| Content::default())
    }
}

impl<'de> Deserialize<'de> for Content {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(ContentVisitor)
    }
}

struct PayloadVisitor {
    ignore_output: bool,
}

impl<'de> Visitor<'de> for PayloadVisitor {
    type Value = Option<Payload>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("any JSON value")
    }

    lenient!(Option<Payload>);

    fn visit_str<E>(self, _: &str) -> Result<Option<Payload>, E> {
        Ok(None)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Option<Payload>, A::Error> {
        drain_seq(seq).map(|()| None)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Option<Payload>, A::Error> {
        let mut payload = Payload::default();
        while let Some(Key(key)) = map.next_key()? {
            match key.map(|index| KEYS[index]) {
                Some("type") => payload.kind = map.next_value::<Text>()?.0,
                Some("role") => payload.role = map.next_value::<Text>()?.0,
                Some("call_id") => payload.call_id = map.next_value::<Text>()?.0,
                Some("name") => payload.name = map.next_value::<Text>()?.0,
                Some("content") => payload.content = map.next_value()?,
                Some("summary") => payload.summary = map.next_value()?,
                Some("output") => {
                    if self.ignore_output {
                        map.next_value::<IgnoredAny>()?;
                    } else {
                        payload.output = map.next_value()?;
                    }
                }
                Some("arguments") => payload.arguments = map.next_value()?,
                Some("input") => payload.input = map.next_value()?,
                Some("action") => payload.action = map.next_value()?,
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(Some(payload))
    }
}

struct PayloadSeed {
    ignore_output: bool,
}

impl<'de> serde::de::DeserializeSeed<'de> for PayloadSeed {
    type Value = Option<Payload>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(PayloadVisitor {
            ignore_output: self.ignore_output,
        })
    }
}

struct RecordVisitor {
    ignore_output: bool,
}

impl<'de> Visitor<'de> for RecordVisitor {
    type Value = Record;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("any JSON value")
    }

    lenient!(Record);

    fn visit_str<E>(self, _: &str) -> Result<Record, E> {
        Ok(Record::default())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Record, A::Error> {
        drain_seq(seq).map(|()| Record::default())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Record, A::Error> {
        let mut record = Record::default();
        while let Some(Key(key)) = map.next_key()? {
            match key.map(|index| KEYS[index]) {
                Some("type") => record.kind = map.next_value::<Text>()?.0,
                Some("payload") => {
                    record.payload = map.next_value_seed(PayloadSeed {
                        ignore_output: self.ignore_output,
                    })?
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(record)
    }
}

impl<'de> Deserialize<'de> for Record {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(RecordVisitor {
            ignore_output: false,
        })
    }
}

pub(super) struct LightRecord(pub Record);

impl<'de> Deserialize<'de> for LightRecord {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer
            .deserialize_any(RecordVisitor {
                ignore_output: true,
            })
            .map(LightRecord)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn light_output_stripping_leaves_valid_json() {
        let line = br#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"  ok\n"}}"#;
        let stripped = super::super::strip_light_outputs(line).unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&stripped).unwrap();
        assert_eq!(parsed["payload"]["output"], "");
    }

    use super::*;
    use hl_core::AgentEvent;

    #[test]
    fn the_newest_rollouts_are_found_in_every_folder() {
        let home = tempfile::tempdir().unwrap();
        let write = |folder: &str, name: String| {
            let folder = home.path().join("sessions").join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join(name), "").unwrap();
        };
        write("2025/12/31", "rollout-2025-12-31.jsonl".into());
        for i in 0..150 {
            write("2026/01/02", format!("rollout-2026-01-02-{i:03}.jsonl"));
            write("2026/02/01", format!("rollout-2026-02-01-{i:03}.jsonl"));
        }
        for i in 0..super::super::PER_STORE {
            write("", format!("rollout-2024-{i:03}.jsonl"));
        }
        write("moved", "rollout-2026-03-01.jsonl".into());
        let names: Vec<_> = files(home.path())
            .into_iter()
            .map(|(_, path)| path.file_name().unwrap().to_str().unwrap().to_owned())
            .collect();
        assert_eq!(names.len(), super::super::PER_STORE);
        assert_eq!(names[0], "rollout-2026-03-01.jsonl");
        assert_eq!(names[150], "rollout-2026-02-01-000.jsonl");
        assert_eq!(names[199], "rollout-2026-01-02-101.jsonl");
    }
    use std::io::Write;

    fn value_build(entries: impl IntoIterator<Item = Value>) -> Builder {
        let mut builder = Builder::default();
        for entry in entries {
            if entry["type"] != "response_item" {
                continue;
            }
            let item = &entry["payload"];
            let call = item["call_id"].as_str().unwrap_or_default();
            match item["type"].as_str().unwrap_or_default() {
                "message" => match item["role"].as_str() {
                    Some("user") => {
                        let content = &item["content"];
                        let text = text_of(content);
                        if user_text(&text).is_some() {
                            builder.user(&text);
                        } else if has_attachment(content) {
                            builder.user("[attachment]");
                        }
                    }
                    Some("assistant") => builder.assistant(&text_of(&item["content"])),
                    _ => {}
                },
                "reasoning" => builder.thought(&text_of(&item["summary"])),
                "function_call" => builder.tool(
                    call,
                    item["name"].as_str().unwrap_or("tool"),
                    &item["arguments"],
                ),
                "custom_tool_call" => builder.tool(
                    call,
                    item["name"].as_str().unwrap_or("tool"),
                    &item["input"],
                ),
                "local_shell_call" => builder.tool(call, "shell", &item["action"]),
                "web_search_call" => builder.tool(call, "web search", &item["action"]),
                "function_call_output" | "custom_tool_call_output" => {
                    builder.output(call, &text_of(&item["output"]));
                }
                _ => {}
            }
        }
        builder
    }

    #[test]
    fn typed_records_rebuild_the_same_events_as_json_values() {
        let fixture = [
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"first \u00e9 question"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"one"},"two",{"text":3},{"text":"four","annotations":[{"x":[1,2,{"y":null}]}]},7,null,[1]]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":"plain string"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":{"text":"object content"}}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":42}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_image","image_url":"x"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","type":"input_image","text":"<environment_context>x</environment_context>"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_image","type":"input_text","text":"<environment_context>x</environment_context>"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":5,"text":"<x>y</x>"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":"dup a","text":"dup b"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":7,"content":"ignored"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"system","content":"ignored"}}"#,
            r#"{"ty\u0070e":"response_item","payload":{"type":"message","role":"user","content":"escaped keys"}}"#,
            r#"{"type":"response_item","type":"event_msg","payload":{"type":"message","role":"user","content":"overridden type"}}"#,
            r#"{"type":"event_msg","type":"response_item","payload":{"type":"message","role":"user","content":"last type wins"}}"#,
            r#"{"type":"response_item","payload":{"type":"reasoning","summary":[{"type":"summary_text","text":"**Plan** it"}],"encrypted_content":"abc"}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"cargo test\"}","call_id":"c1"}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call","name":["x"],"arguments":{"command":["ls","-la"]},"call_id":9}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"  ok\n"}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":{"content":"nested"}}}"#,
            r#"{"type":"response_item","payload":{"type":"custom_tool_call","name":"apply_patch","input":"*** Begin Patch\n*** Update File: a.rs","call_id":"c2"}}"#,
            r#"{"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"c2","output":["a",{"text":"b"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"local_shell_call","action":{"command":["git","status"]},"call_id":"c3"}}"#,
            r#"{"type":"response_item","payload":{"type":"web_search_call","action":{"query":"rust serde"}}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call","arguments":"{\"cmd\":\"first\"}","arguments":"{\"cmd\":\"second\"}"}}"#,
            r#"{"type":"response_item","payload":null}"#,
            r#"{"type":"response_item","payload":"text"}"#,
            r#"{"type":"response_item","payload":[{"type":"message"}]}"#,
            r#"{"type":"response_item"}"#,
            r#"["response_item"]"#,
            r#""response_item""#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":"broken"}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":"bad \q escape"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":"trailing"}} x"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":"second turn"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"closing"}]}}"#,
        ];
        let values: Vec<Value> = fixture
            .iter()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        let records: Vec<Record> = fixture
            .iter()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        assert_eq!(records.len(), values.len());
        let expected = value_build(values).finish();
        assert!(expected.len() > 10);
        assert_eq!(build(records).finish(), expected);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout.jsonl");
        let mut text = String::new();
        for _ in 0..80 {
            text.push_str(&fixture.join("\n"));
            text.push('\n');
        }
        std::fs::write(&path, text).unwrap();
        let markers = &["\"response_item\""];
        let expected = value_build(lines::<Value>(&path, markers).unwrap()).finish();
        assert_eq!(
            build(lines::<Record>(&path, markers).unwrap()).finish(),
            expected
        );
        assert_eq!(load(&path).unwrap().finish(), expected);
    }

    #[test]
    fn a_large_rollout_loads_the_same_final_turns_from_its_tail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout.jsonl");
        let mut text = String::new();
        for turn in 0..1300 {
            text.push_str(&format!(
                "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"question {turn}\"}}]}}}}\n{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"answer {turn}\"}}]}}}}\n"
            ));
        }
        std::fs::write(&path, text).unwrap();
        let markers = &["\"response_item\""];
        let full = build(lines(&path, markers).unwrap()).finish();
        let tail = load(&path).unwrap().finish();
        assert_eq!(tail, full);
    }

    #[test]
    fn complete_rollout_loading_retains_early_turns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout.jsonl");
        let mut text = String::new();
        for turn in 0..1300 {
            text.push_str(&format!(
                "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"question {turn:04}\"}}]}}}}\n{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"answer {turn:04}\"}}]}}}}\n"
            ));
        }
        std::fs::write(&path, text).unwrap();
        for light in [false, true] {
            let builder = if light {
                load_light_complete(&path).unwrap()
            } else {
                load_complete(&path).unwrap()
            };
            let events = builder.finish_unbounded();
            let users = events
                .iter()
                .filter(|event| matches!(event, hl_core::AgentEvent::UserMessage(_)))
                .count();
            assert_eq!(users, 1300);
            assert!(events.iter().any(
                |event| matches!(event, hl_core::AgentEvent::UserMessage(text) if text == "question 0005")
            ));
        }
    }

    #[test]
    fn scan_titles_shell_command_and_image_sessions_after_their_requests() {
        let home = tempfile::tempdir().unwrap();
        let day = home.path().join("sessions/2026/11/29");
        std::fs::create_dir_all(&day).unwrap();
        let shell_path = day.join("rollout-2026-11-29T10-00-00-shell.jsonl");
        std::fs::write(
            &shell_path,
            concat!(
                r#"{"type":"session_meta","payload":{"id":"shell","cwd":"/code/api"}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<user_shell_command>\n<command>\ncat notes.md\n</command>\n<result>\nExit code: 0\nOutput:\n</user_shell_command> ends the envelope\n</result>\n</user_shell_command>"}]}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Fix the failing login test"}]}}"#,
                "\n",
            ),
        )
        .unwrap();
        let image_path = day.join("rollout-2026-11-29T10-01-00-image.jsonl");
        std::fs::write(
            &image_path,
            concat!(
                r#"{"type":"session_meta","payload":{"id":"image","cwd":"/code/api"}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<image name=[Image #1] path=\"/tmp/shot.png\">"},{"type":"input_image","image_url":"data:image/png;base64,iVBORw0KGgo="},{"type":"input_text","text":"</image>"},{"type":"input_text","text":"Why is this button red?"}]}}"#,
                "\n",
            ),
        )
        .unwrap();

        let mixed_path = day.join("rollout-2026-11-29T10-02-00-mixed.jsonl");
        std::fs::write(
            &mixed_path,
            concat!(
                r#"{"type":"session_meta","payload":{"id":"mixed","cwd":"/code/api"}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<user_shell_command>\n<command>\ncat notes.md\n</command>\n<result>\nExit code: 1\nOutput:\nmissing\n</result>\n</user_shell_command>\nWhy did this fail?"}]}}"#,
                "\n",
            ),
        )
        .unwrap();

        let store = (
            super::super::AccountRef::from_slot(hl_core::AccountSlot::CodexMain),
            home.path().to_owned(),
        );
        let found = scan(&SessionLogs::new(&store, files), None);
        let titles: HashMap<_, _> = found
            .iter()
            .map(|session| (session.native_id.as_str(), session.title.as_str()))
            .collect();
        assert_eq!(titles.get("shell"), Some(&"Fix the failing login test"));
        assert_eq!(titles.get("image"), Some(&"Why is this button red?"));
        assert_eq!(titles.get("mixed"), Some(&"Why did this fail?"));
    }

    #[test]
    fn reads_a_codex_rollout_as_a_session_and_a_transcript() {
        let home = tempfile::tempdir().unwrap();
        let day = home.path().join("sessions/2026/11/29");
        std::fs::create_dir_all(&day).unwrap();
        let path = day.join("rollout-2026-11-29T10-00-00-abc.jsonl");
        let mut file = std::fs::File::create(&path).unwrap();
        for line in [
            r#"{"type":"session_meta","payload":{"id":"abc","cwd":"/code/api"}}"#,
            r#"{"type":"turn_context","payload":{"turn_id":"turn-1","cwd":"/code/api"}}"#,
            r#"{"type":"turn_context","payload":{"turn_id":"turn-1","cwd":"/code/api"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>x</environment_context>"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"add retry to the client"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"cargo test\"}","call_id":"c1"}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"ok"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Done."}]}}"#,
            r#"{"type":"turn_context","payload":{"turn_id":"turn-2","cwd":"/code/api"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_image","image_url":"file:image.png"}]}}"#,
        ] {
            writeln!(file, "{line}").unwrap();
        }
        std::fs::write(
            home.path().join("session_index.jsonl"),
            r#"{"id":"abc","thread_name":"Add retry"}"#,
        )
        .unwrap();
        let store = (
            super::super::AccountRef::from_slot(hl_core::AccountSlot::CodexAlt),
            home.path().to_owned(),
        );
        let found = scan(&SessionLogs::new(&store, files), None);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].title, "Add retry");
        assert_eq!(found[0].cwd, PathBuf::from("/code/api"));
        let (ids, users) = turn_ids(&path).unwrap();
        assert_eq!(ids, ["turn-1", "turn-2"]);
        assert_eq!(users, 2);
        let events = load(&path).unwrap().finish();
        assert_eq!(
            events[0],
            AgentEvent::UserMessage("add retry to the client".into())
        );
        assert!(
            matches!(&events[1], AgentEvent::ToolCall(call) if call.title == "exec_command  cargo test")
        );
        assert!(matches!(events[2], AgentEvent::ToolUpdate(_)));
        assert_eq!(events[3], AgentEvent::TextDelta("Done.".into()));
        assert_eq!(events[5], AgentEvent::UserMessage("[attachment]".into()));
    }
}

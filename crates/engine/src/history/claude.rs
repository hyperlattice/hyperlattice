use super::{
    AccountRef, Builder, FileFingerprint, Found, HeaderScanCache, Source, clipped_output, lines,
    parallel_filter_map, scan_header, tail_values, text_of, title_from,
};
use serde::de::{Deserialize, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use std::fmt;
use std::path::{Path, PathBuf};

pub(super) fn scan(
    account: &AccountRef,
    home: &Path,
    limit: usize,
    cache: Option<&HeaderScanCache>,
) -> Vec<Found> {
    let mut files: Vec<(FileFingerprint, PathBuf)> = std::fs::read_dir(home.join("projects"))
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(|project| {
            std::fs::read_dir(project.path())
                .into_iter()
                .flatten()
                .flatten()
        })
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == "jsonl")
                && !path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("agent-"))
        })
        .filter_map(|path| Some((FileFingerprint::at(&path)?, path)))
        .collect();
    files.sort_by_key(|file| std::cmp::Reverse(file.0.modified_key()));
    files.truncate(limit);
    parallel_filter_map(&files, |(fingerprint, path)| {
        let (cwd, title) = cache
            .and_then(|cache| cache.claude(path, *fingerprint))
            .or_else(|| {
                let parsed = header(path)?;
                if let Some(cache) = cache {
                    cache.insert_claude(path, *fingerprint, &parsed.0, parsed.1.as_deref());
                }
                Some(parsed)
            })?;
        Some(Found {
            account: account.clone(),
            native_id: path.file_stem()?.to_string_lossy().into_owned(),
            title: title?,
            cwd,
            updated_at: fingerprint.time(),
            source: Source::Claude(path.clone()),
        })
    })
}

fn header(path: &Path) -> Option<(PathBuf, Option<String>)> {
    let mut cwd = None;
    let mut custom = None;
    let mut generated = None;
    let mut first = None;
    scan_header(path, |line| {
        let wanted = (cwd.is_none() && line.contains("\"cwd\""))
            || line.contains("\"custom-title\"")
            || line.contains("\"ai-title\"")
            || (first.is_none() && line.contains("\"user\""));
        if wanted && let Ok(entry) = serde_json::from_str::<Value>(line) {
            if cwd.is_none() {
                cwd = entry["cwd"].as_str().map(PathBuf::from);
            }
            match entry["type"].as_str() {
                Some("custom-title") => custom = entry["customTitle"].as_str().map(str::to_owned),
                Some("ai-title") => generated = entry["aiTitle"].as_str().map(str::to_owned),
                Some("user")
                    if first.is_none()
                        && entry["isSidechain"] != true
                        && entry["isMeta"] != true =>
                {
                    first = title_from(&user_blocks(&entry["message"]["content"]));
                }
                _ => {}
            }
        }
        true
    });
    Some((cwd?, custom.or(generated).or(first)))
}

fn user_blocks(content: &Value) -> String {
    match content {
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        other => text_of(other),
    }
}

pub(super) fn load(path: &Path) -> Result<Builder, String> {
    let markers = &["\"user\"", "\"assistant\""];
    if let Some((values, complete)) = tail_values(path, markers)? {
        let builder = build(values);
        if complete || builder.enough() {
            return Ok(builder);
        }
    }
    Ok(build(lines::<Record>(path, markers)?))
}

pub(super) fn build(entries: impl IntoIterator<Item = Record>) -> Builder {
    let mut builder = Builder::default();
    for entry in entries {
        if entry.sidechain || entry.meta {
            continue;
        }
        match entry.kind.as_deref() {
            Some("user") => {
                let mut user_text = String::new();
                match entry.content {
                    MessageContent::Text(text) => user_text = text,
                    MessageContent::Blocks(blocks) => {
                        let mut first = true;
                        for block in blocks {
                            if block.kind.as_deref() == Some("tool_result") {
                                builder.output_prepared(
                                    block.tool_use_id.as_deref().unwrap_or_default(),
                                    block.content.text,
                                );
                            }
                            if block.kind.as_deref() == Some("text")
                                && let Some(text) = &block.text
                            {
                                if !first {
                                    user_text.push('\n');
                                }
                                first = false;
                                user_text.push_str(text);
                            }
                        }
                    }
                    MessageContent::Missing | MessageContent::Other => {}
                }
                builder.user(&user_text);
            }
            Some("assistant") => match entry.content {
                MessageContent::Text(text) => builder.assistant(&text),
                MessageContent::Blocks(blocks) => {
                    for block in blocks {
                        match block.kind.as_deref() {
                            Some("text") => {
                                builder.assistant(block.text.as_deref().unwrap_or_default())
                            }
                            Some("thinking") => {
                                builder.thought(block.thinking.as_deref().unwrap_or_default())
                            }
                            Some("tool_use") => builder.tool(
                                block.id.as_deref().unwrap_or_default(),
                                block.name.as_deref().unwrap_or("tool"),
                                &block.input,
                            ),
                            _ => {}
                        }
                    }
                }
                MessageContent::Missing | MessageContent::Other => {}
            },
            _ => {}
        }
    }
    builder
}

#[derive(Default)]
pub(super) struct Record {
    kind: Option<String>,
    sidechain: bool,
    meta: bool,
    content: MessageContent,
}

#[derive(Default)]
enum MessageContent {
    #[default]
    Missing,
    Text(String),
    Blocks(Vec<Block>),
    Other,
}

struct Block {
    kind: Option<String>,
    text: Option<String>,
    thinking: Option<String>,
    id: Option<String>,
    name: Option<String>,
    input: Value,
    tool_use_id: Option<String>,
    content: TextValue,
}

impl Default for Block {
    fn default() -> Self {
        Self {
            kind: None,
            text: None,
            thinking: None,
            id: None,
            name: None,
            input: Value::Null,
            tool_use_id: None,
            content: TextValue::default(),
        }
    }
}

#[derive(Default)]
struct TextValue {
    text: String,
}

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

struct OptionalText;

impl<'de> Visitor<'de> for OptionalText {
    type Value = Option<String>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("any JSON value")
    }

    lenient!(Option<String>);

    fn visit_str<E>(self, text: &str) -> Result<Self::Value, E> {
        Ok(Some(text.to_owned()))
    }

    fn visit_string<E>(self, text: String) -> Result<Self::Value, E> {
        Ok(Some(text))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        drain_seq(seq).map(|()| None)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        drain_map(map).map(|()| None)
    }
}

fn optional_text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    deserializer.deserialize_any(OptionalText)
}

struct BoolValue;

impl<'de> Visitor<'de> for BoolValue {
    type Value = bool;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("any JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
        Ok(value)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
        Ok(false)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
        Ok(false)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
        Ok(false)
    }

    fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
        Ok(false)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(false)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        drain_seq(seq).map(|()| false)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        drain_map(map).map(|()| false)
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

const KEYS: [&str; 11] = [
    "type",
    "isSidechain",
    "isMeta",
    "message",
    "content",
    "text",
    "thinking",
    "id",
    "name",
    "input",
    "tool_use_id",
];

impl<'de> Deserialize<'de> for TextValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TextValueVisitor;

        impl<'de> Visitor<'de> for TextValueVisitor {
            type Value = TextValue;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("any JSON value")
            }

            lenient!(TextValue);

            fn visit_str<E>(self, text: &str) -> Result<Self::Value, E> {
                Ok(TextValue {
                    text: clipped_output(text),
                })
            }

            fn visit_string<E>(self, text: String) -> Result<Self::Value, E> {
                Ok(TextValue {
                    text: clipped_output(&text),
                })
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = TextValue::default();
                let mut first = true;
                while let Some(part) = seq.next_element::<TextPart>()? {
                    if let Some(text) = part.text {
                        if !first {
                            out.text.push('\n');
                        }
                        first = false;
                        out.text.push_str(&text);
                    }
                }
                out.text = clipped_output(&out.text);
                Ok(out)
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map).map(|()| TextValue::default())
            }
        }

        deserializer.deserialize_any(TextValueVisitor)
    }
}

#[derive(Default)]
struct TextPart {
    text: Option<String>,
}

impl<'de> Deserialize<'de> for TextPart {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TextPartVisitor;

        impl<'de> Visitor<'de> for TextPartVisitor {
            type Value = TextPart;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("any JSON value")
            }

            lenient!(TextPart);

            fn visit_str<E>(self, text: &str) -> Result<Self::Value, E> {
                Ok(TextPart {
                    text: Some(text.to_owned()),
                })
            }

            fn visit_string<E>(self, text: String) -> Result<Self::Value, E> {
                Ok(TextPart { text: Some(text) })
            }

            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq).map(|()| TextPart { text: None })
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut text = None;
                while let Some(Key(key)) = map.next_key()? {
                    match key.map(|index| KEYS[index]) {
                        Some("text") => text = map.next_value_seed(OptionalTextSeed)?,
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(TextPart { text })
            }
        }

        deserializer.deserialize_any(TextPartVisitor)
    }
}

struct OptionalTextSeed;

impl<'de> serde::de::DeserializeSeed<'de> for OptionalTextSeed {
    type Value = Option<String>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        optional_text(deserializer)
    }
}

struct BoolSeed;

impl<'de> serde::de::DeserializeSeed<'de> for BoolSeed {
    type Value = bool;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(BoolValue)
    }
}

impl<'de> Deserialize<'de> for Block {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct BlockVisitor;

        impl<'de> Visitor<'de> for BlockVisitor {
            type Value = Block;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("any JSON value")
            }

            lenient!(Block);

            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(Block::default())
            }

            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq).map(|()| Block::default())
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut block = Block::default();
                while let Some(Key(key)) = map.next_key()? {
                    match key.map(|index| KEYS[index]) {
                        Some("type") => block.kind = map.next_value_seed(OptionalTextSeed)?,
                        Some("text") => block.text = map.next_value_seed(OptionalTextSeed)?,
                        Some("thinking") => {
                            block.thinking = map.next_value_seed(OptionalTextSeed)?;
                        }
                        Some("id") => block.id = map.next_value_seed(OptionalTextSeed)?,
                        Some("name") => block.name = map.next_value_seed(OptionalTextSeed)?,
                        Some("input") => block.input = map.next_value()?,
                        Some("tool_use_id") => {
                            block.tool_use_id = map.next_value_seed(OptionalTextSeed)?;
                        }
                        Some("content") => block.content = map.next_value()?,
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(block)
            }
        }

        deserializer.deserialize_any(BlockVisitor)
    }
}

impl<'de> Deserialize<'de> for MessageContent {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ContentVisitor;

        impl<'de> Visitor<'de> for ContentVisitor {
            type Value = MessageContent;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("any JSON value")
            }

            lenient!(MessageContent);

            fn visit_str<E>(self, text: &str) -> Result<Self::Value, E> {
                Ok(MessageContent::Text(text.to_owned()))
            }

            fn visit_string<E>(self, text: String) -> Result<Self::Value, E> {
                Ok(MessageContent::Text(text))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut blocks = Vec::new();
                while let Some(block) = seq.next_element::<Block>()? {
                    blocks.push(block);
                }
                Ok(MessageContent::Blocks(blocks))
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map).map(|()| MessageContent::Other)
            }
        }

        deserializer.deserialize_any(ContentVisitor)
    }
}

impl<'de> Deserialize<'de> for Record {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RecordVisitor;

        impl<'de> Visitor<'de> for RecordVisitor {
            type Value = Record;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("any JSON value")
            }

            lenient!(Record);

            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(Record::default())
            }

            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq).map(|()| Record::default())
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut record = Record::default();
                while let Some(Key(key)) = map.next_key()? {
                    match key.map(|index| KEYS[index]) {
                        Some("type") => record.kind = map.next_value_seed(OptionalTextSeed)?,
                        Some("isSidechain") => {
                            record.sidechain = map.next_value_seed(BoolSeed)?;
                        }
                        Some("isMeta") => record.meta = map.next_value_seed(BoolSeed)?,
                        Some("message") => {
                            record.content = map.next_value_seed(MessageSeed)?;
                        }
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(record)
            }
        }

        deserializer.deserialize_any(RecordVisitor)
    }
}

struct MessageSeed;

impl<'de> serde::de::DeserializeSeed<'de> for MessageSeed {
    type Value = MessageContent;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct MessageVisitor;

        impl<'de> Visitor<'de> for MessageVisitor {
            type Value = MessageContent;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("any JSON value")
            }

            lenient!(MessageContent);

            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(MessageContent::Missing)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq).map(|()| MessageContent::Missing)
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut content = MessageContent::Missing;
                while let Some(Key(key)) = map.next_key()? {
                    match key.map(|index| KEYS[index]) {
                        Some("content") => content = map.next_value()?,
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(content)
            }
        }

        deserializer.deserialize_any(MessageVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_core::AgentEvent;

    fn value_build(entries: impl IntoIterator<Item = Value>) -> Builder {
        let mut builder = Builder::default();
        for entry in entries {
            if entry["isSidechain"] == true || entry["isMeta"] == true {
                continue;
            }
            let content = &entry["message"]["content"];
            match entry["type"].as_str() {
                Some("user") => {
                    for block in content.as_array().into_iter().flatten() {
                        if block["type"] == "tool_result" {
                            builder.output(
                                block["tool_use_id"].as_str().unwrap_or_default(),
                                &text_of(&block["content"]),
                            );
                        }
                    }
                    builder.user(&user_blocks(content));
                }
                Some("assistant") => {
                    for block in content.as_array().into_iter().flatten() {
                        match block["type"].as_str() {
                            Some("text") => {
                                builder.assistant(block["text"].as_str().unwrap_or_default())
                            }
                            Some("thinking") => {
                                builder.thought(block["thinking"].as_str().unwrap_or_default())
                            }
                            Some("tool_use") => builder.tool(
                                block["id"].as_str().unwrap_or_default(),
                                block["name"].as_str().unwrap_or("tool"),
                                &block["input"],
                            ),
                            _ => {}
                        }
                    }
                    if let Value::String(text) = content {
                        builder.assistant(text);
                    }
                }
                _ => {}
            }
        }
        builder
    }

    #[test]
    fn typed_records_rebuild_the_same_events_as_json_values() {
        let fixture = [
            r#"{"type":"user","message":{"content":"plain user question"}}"#,
            r#"{"type":"user","message":{"content":[{"type":"text","text":"first"},{"type":"text","text":"second"},{"type":"text","text":4},{"type":"tool_result","tool_use_id":"t1","content":"output"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":["one",{"text":"two"},{"text":3},7,{"x":"y"}]}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"answer"},{"type":"thinking","thinking":"**bold** thought"},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"cargo test"}}]}}"#,
            r#"{"type":"assistant","message":{"content":"plain assistant answer"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text"},{"type":"thinking"},{"type":"tool_use"},{"type":"unknown","text":"ignored"},"string",42,null]}}"#,
            r#"{"type":"user","isSidechain":true,"message":{"content":"hidden"}}"#,
            r#"{"type":"user","isMeta":true,"message":{"content":"hidden"}}"#,
            r#"{"type":"user","isSidechain":"true","message":{"content":"not hidden"}}"#,
            r#"{"type":"assistant","message":{"content":42}}"#,
            r#"{"type":"assistant","message":{"content":{"text":"object content"}}}"#,
            r#"{"type":7,"message":{"content":"wrong type kind"}}"#,
            r#"{"type":"assistant","message":7}"#,
            r#"{"ty\u0070e":"assistant","message":{"content":"escaped keys"}}"#,
            r#"{"type":"assistant","type":"user","message":{"content":"overridden type"}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":{"text":"object output"}}]}}"#,
        ];
        for line in fixture {
            let typed: Record = serde_json::from_str(line).unwrap();
            let value: Value = serde_json::from_str(line).unwrap();
            assert_eq!(
                build(std::iter::once(typed)).finish(),
                value_build(std::iter::once(value)).finish(),
                "{line}"
            );
        }
    }

    #[test]
    fn reads_a_claude_project_session() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("projects").join("C--code-api");
        std::fs::create_dir_all(&project).unwrap();
        let path = project.join("5f0c.jsonl");
        std::fs::write(
            &path,
            [
                r#"{"type":"user","cwd":"C:\\code\\api","message":{"role":"user","content":"why is the build red"}}"#,
                r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Checking."},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"cargo build"}}]}}"#,
                r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"error[E0308]"}]}}"#,
                r#"{"type":"ai-title","aiTitle":"Fix the red build"}"#,
            ]
            .join("\n"),
        )
        .unwrap();
        let found = scan(
            &AccountRef::from_slot(hl_core::AccountSlot::ClaudeMain),
            home.path(),
            10,
            None,
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].title, "Fix the red build");
        assert_eq!(found[0].native_id, "5f0c");
        let events = load(&path).unwrap().finish();
        assert_eq!(
            events[0],
            AgentEvent::UserMessage("why is the build red".into())
        );
        assert_eq!(events[1], AgentEvent::TextDelta("Checking.".into()));
        assert!(
            matches!(&events[2], AgentEvent::ToolCall(call) if call.title == "Bash  cargo build")
        );
        assert!(matches!(events[3], AgentEvent::ToolUpdate(_)));
        assert_eq!(events.len(), 5);
    }
    #[test]
    fn typed_records_clip_long_output_like_json_values() {
        let output = format!("  {} trailing  ", "x".repeat(4300));
        let line = serde_json::json!({
            "type": "user",
            "message": {
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "t1",
                    "content": output,
                }]
            }
        })
        .to_string();
        let value: Value = serde_json::from_str(&line).unwrap();
        let record: Record = serde_json::from_str(&line).unwrap();
        assert_eq!(build([record]).finish(), value_build([value]).finish());
    }
}

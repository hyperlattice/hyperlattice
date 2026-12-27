use super::{
    Builder, CachedHeader, Found, HeaderEnd, HeaderScanCache, OutputText, SessionFile, SessionLogs,
    Source, ToolDetail, contains_any_marker, lines, parallel_filter_map, scan_header_from,
    tail_values, text_of, title_from,
};
use serde::de::{Deserialize, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use std::fmt;
use std::path::{Path, PathBuf};

/// More than are kept, because a folder can list an old time for a log that is still open.
const CANDIDATES: usize = 2 * super::PER_STORE;

pub(super) fn files(home: &Path) -> Vec<SessionFile> {
    let mut logs: Vec<_> = std::fs::read_dir(home.join("projects"))
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(|project| {
            std::fs::read_dir(project.path())
                .into_iter()
                .flatten()
                .flatten()
        })
        .map(|entry| {
            // Windows lists the times with the names. Elsewhere each one is a stat.
            let listed = (cfg!(windows) && entry.file_type().is_ok_and(|kind| kind.is_file()))
                .then(|| entry.metadata().ok()?.modified().ok())
                .flatten();
            (listed, entry.path())
        })
        .filter(|(_, path)| {
            path.extension().is_some_and(|ext| ext == "jsonl")
                && !path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("agent-"))
        })
        .collect();
    if cfg!(windows) && logs.len() > CANDIDATES {
        // A log without a listed time could be the newest one.
        logs.select_nth_unstable_by_key(CANDIDATES, |(listed, _)| {
            (listed.is_some(), std::cmp::Reverse(*listed))
        });
        logs.truncate(CANDIDATES);
    }
    super::recently_modified(logs.into_iter().map(|(_, path)| path).collect())
}

pub(super) fn scan(logs: &SessionLogs<'_>, cache: Option<&HeaderScanCache>) -> Vec<Found> {
    parallel_filter_map(&logs.files, |(fingerprint, path)| {
        let key = format!("claude:{}", path.display());
        let header =
            HeaderScanCache::header(cache, key, path, *fingerprint, |known| header(path, known))?;
        let CachedHeader::Claude { cwd, title, .. } = header else {
            return None;
        };
        Some(Found {
            account: logs.account.clone(),
            native_id: path.file_stem()?.to_string_lossy().into_owned(),
            title: title?,
            cwd,
            updated_at: fingerprint.time(),
            source: Source::Claude(path.clone()),
        })
    })
}

#[derive(serde::Deserialize)]
struct HeaderEntry {
    #[serde(rename = "type")]
    kind: Option<String>,
    cwd: Option<String>,
    #[serde(rename = "customTitle")]
    custom_title: Option<String>,
    #[serde(rename = "aiTitle")]
    ai_title: Option<String>,
    #[serde(rename = "isSidechain")]
    is_sidechain: Option<bool>,
    #[serde(rename = "isMeta")]
    is_meta: Option<bool>,
    message: Option<HeaderMessage>,
}

#[derive(serde::Deserialize)]
struct HeaderMessage {
    content: Option<Value>,
}

/// The titles a log has had so far. Each one falls back to the next.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Titles {
    custom: Option<String>,
    generated: Option<String>,
    first: Option<String>,
}

fn header(
    path: &Path,
    known: Option<(CachedHeader, u64)>,
) -> Option<(CachedHeader, Option<HeaderEnd>)> {
    let (mut cwd, titles, start) = match known {
        Some((
            CachedHeader::Claude {
                cwd,
                titles: Some(titles),
                ..
            },
            start,
        )) => (Some(cwd), titles, start),
        _ => (None, Titles::default(), 0),
    };
    let Titles {
        mut custom,
        mut generated,
        mut first,
    } = titles;
    let end = scan_header_from(path, start, |line| {
        let wanted = (cwd.is_none() && line.contains("\"cwd\""))
            || contains_any_marker(line, &["\"custom-title\"", "\"ai-title\""])
            || (first.is_none() && line.contains("\"user\""));
        if wanted && let Ok(entry) = sonic_rs::from_slice::<HeaderEntry>(line.as_bytes()) {
            if cwd.is_none() {
                cwd = entry.cwd.map(PathBuf::from);
            }
            match entry.kind.as_deref() {
                Some("custom-title") => {
                    custom = entry.custom_title.as_deref().and_then(title_from);
                }
                Some("ai-title") => {
                    generated = entry.ai_title.as_deref().and_then(title_from);
                }
                Some("user")
                    if first.is_none()
                        && entry.is_sidechain != Some(true)
                        && entry.is_meta != Some(true) =>
                {
                    if let Some(content) = entry.message.and_then(|message| message.content) {
                        first = title_from(&user_blocks(&content));
                    }
                }
                _ => {}
            }
        }
        true
    });
    let header = CachedHeader::Claude {
        cwd: cwd?,
        title: custom
            .as_ref()
            .or(generated.as_ref())
            .or(first.as_ref())
            .cloned(),
        titles: Some(Titles {
            custom,
            generated,
            first,
        }),
    };
    Some((header, end))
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

pub(super) fn load_complete(path: &Path) -> Result<Builder, String> {
    Ok(build(lines::<Record>(
        path,
        &["\"user\"", "\"assistant\""],
    )?))
}

pub(super) fn load_light_complete(path: &Path) -> Result<Builder, String> {
    Ok(build(
        super::lines_transformed::<LightRecord>(
            path,
            &["\"user\"", "\"assistant\""],
            super::strip_light_outputs,
        )?
        .map(|record| record.0),
    ))
}

pub(super) fn load(path: &Path) -> Result<Builder, String> {
    let markers = &["\"user\"", "\"assistant\""];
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
    Ok(build(lines::<Record>(path, markers)?))
}

pub(super) fn load_light(path: &Path) -> Result<Builder, String> {
    let markers = &["\"user\"", "\"assistant\""];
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

fn apply_record(builder: &mut Builder, mut entry: Record) {
    if entry.sidechain || entry.meta {
        return;
    }
    match entry.kind.as_deref() {
        Some("user") => {
            if let Content::Blocks(blocks) = &entry.content {
                let text = blocks
                    .iter()
                    .filter(|block| block.kind.as_deref() == Some("text"))
                    .filter_map(|block| block.text.as_deref())
                    .collect::<Vec<_>>()
                    .join("\n");
                let blocks = std::mem::take(&mut entry.content);
                if let Content::Blocks(blocks) = blocks {
                    for block in blocks {
                        if block.kind.as_deref() == Some("tool_result") {
                            builder.output_clipped(
                                block.tool_use_id.as_deref().unwrap_or_default(),
                                block.output.0,
                            );
                        }
                    }
                }
                builder.user(&text);
            } else if let Content::Scalar(text) = &entry.content {
                builder.user(text);
            }
        }
        Some("assistant") => match std::mem::take(&mut entry.content) {
            Content::Blocks(blocks) => {
                for block in blocks {
                    match block.kind.as_deref() {
                        Some("text") => {
                            if let Some(text) = block.text {
                                builder.assistant_owned(text);
                            }
                        }
                        Some("thinking") => {
                            if let Some(text) = block.thinking {
                                builder.thought_owned(text);
                            }
                        }
                        Some("tool_use") => builder.tool_detail(
                            block.id.as_deref().unwrap_or_default(),
                            block.name.as_deref().unwrap_or("tool"),
                            block.input,
                        ),
                        _ => {}
                    }
                }
            }
            Content::Scalar(text) => builder.assistant_owned(text),
            Content::Other => {}
        },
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
    let markers = &["\"user\"", "\"assistant\""];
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
    sidechain: bool,
    meta: bool,
    content: Content,
}

#[derive(Default)]
enum Content {
    #[default]
    Other,
    Scalar(String),
    Blocks(Vec<Block>),
}

#[derive(Default)]
struct Block {
    kind: Option<String>,
    text: Option<String>,
    thinking: Option<String>,
    id: Option<String>,
    name: Option<String>,
    tool_use_id: Option<String>,
    input: ToolDetail,
    output: OutputText,
}

#[derive(Default)]
struct Text(Option<String>);

#[derive(Default)]
struct Bool(bool);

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

struct BoolVisitor;

impl<'de> Visitor<'de> for BoolVisitor {
    type Value = Bool;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("any JSON value")
    }

    fn visit_i64<E>(self, _: i64) -> Result<Bool, E> {
        Ok(Bool(false))
    }

    fn visit_u64<E>(self, _: u64) -> Result<Bool, E> {
        Ok(Bool(false))
    }

    fn visit_f64<E>(self, _: f64) -> Result<Bool, E> {
        Ok(Bool(false))
    }

    fn visit_unit<E>(self) -> Result<Bool, E> {
        Ok(Bool(false))
    }

    fn visit_bool<E>(self, value: bool) -> Result<Bool, E> {
        Ok(Bool(value))
    }

    fn visit_str<E>(self, _: &str) -> Result<Bool, E> {
        Ok(Bool(false))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Bool, A::Error> {
        drain_seq(seq).map(|()| Bool(false))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Bool, A::Error> {
        drain_map(map).map(|()| Bool(false))
    }
}

impl<'de> Deserialize<'de> for Bool {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(BoolVisitor)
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

struct ContentVisitor {
    ignore_output: bool,
}

impl<'de> Visitor<'de> for ContentVisitor {
    type Value = Content;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("message content")
    }

    lenient!(Content);

    fn visit_str<E>(self, text: &str) -> Result<Content, E> {
        Ok(Content::Scalar(text.to_owned()))
    }

    fn visit_string<E>(self, text: String) -> Result<Content, E> {
        Ok(Content::Scalar(text))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Content, A::Error> {
        let mut blocks = Vec::new();
        while let Some(block) = seq.next_element_seed(BlockSeed {
            ignore_output: self.ignore_output,
        })? {
            blocks.push(block);
        }
        Ok(Content::Blocks(blocks))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Content, A::Error> {
        drain_map(map).map(|()| Content::Other)
    }
}

impl<'de> Deserialize<'de> for Content {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(ContentVisitor {
            ignore_output: false,
        })
    }
}

struct ContentSeed {
    ignore_output: bool,
}

impl<'de> serde::de::DeserializeSeed<'de> for ContentSeed {
    type Value = Content;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(ContentVisitor {
            ignore_output: self.ignore_output,
        })
    }
}

struct BlockVisitor {
    ignore_output: bool,
}

impl<'de> Visitor<'de> for BlockVisitor {
    type Value = Block;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("content block")
    }

    lenient!(Block);

    fn visit_str<E>(self, _: &str) -> Result<Block, E> {
        Ok(Block::default())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Block, A::Error> {
        drain_seq(seq).map(|()| Block::default())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Block, A::Error> {
        let mut block = Block::default();
        while let Some(Key(key)) = map.next_key()? {
            match key.map(|index| KEYS[index]) {
                Some("type") => block.kind = map.next_value::<Text>()?.0,
                Some("text") => block.text = map.next_value::<Text>()?.0,
                Some("thinking") => block.thinking = map.next_value::<Text>()?.0,
                Some("id") => block.id = map.next_value::<Text>()?.0,
                Some("name") => block.name = map.next_value::<Text>()?.0,
                Some("tool_use_id") => block.tool_use_id = map.next_value::<Text>()?.0,
                Some("input") => block.input = map.next_value()?,
                Some("content") => {
                    if self.ignore_output {
                        map.next_value::<IgnoredAny>()?;
                    } else {
                        block.output = map.next_value()?;
                    }
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(block)
    }
}

impl<'de> Deserialize<'de> for Block {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(BlockVisitor {
            ignore_output: false,
        })
    }
}

struct BlockSeed {
    ignore_output: bool,
}

impl<'de> serde::de::DeserializeSeed<'de> for BlockSeed {
    type Value = Block;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(BlockVisitor {
            ignore_output: self.ignore_output,
        })
    }
}

struct Message(Content);

impl Default for Message {
    fn default() -> Self {
        Message(Content::Other)
    }
}

struct MessageVisitor {
    ignore_output: bool,
}

impl<'de> Visitor<'de> for MessageVisitor {
    type Value = Message;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("message")
    }

    lenient!(Message);

    fn visit_str<E>(self, _: &str) -> Result<Message, E> {
        Ok(Message(Content::Other))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Message, A::Error> {
        drain_seq(seq).map(|()| Message(Content::Other))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Message, A::Error> {
        let mut content = Content::Other;
        while let Some(Key(key)) = map.next_key()? {
            match key.map(|index| KEYS[index]) {
                Some("content") => {
                    content = map.next_value_seed(ContentSeed {
                        ignore_output: self.ignore_output,
                    })?
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(Message(content))
    }
}

impl<'de> Deserialize<'de> for Message {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(MessageVisitor {
            ignore_output: false,
        })
    }
}

struct MessageSeed {
    ignore_output: bool,
}

impl<'de> serde::de::DeserializeSeed<'de> for MessageSeed {
    type Value = Message;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(MessageVisitor {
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
        formatter.write_str("history record")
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
                Some("isSidechain") => record.sidechain = map.next_value::<Bool>()?.0,
                Some("isMeta") => record.meta = map.next_value::<Bool>()?.0,
                Some("message") => {
                    record.content = map
                        .next_value_seed(MessageSeed {
                            ignore_output: self.ignore_output,
                        })?
                        .0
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
    use super::*;
    use hl_core::AgentEvent;

    #[test]
    fn the_logs_that_changed_last_are_kept() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("projects/code");
        std::fs::create_dir_all(&project).unwrap();
        let start = std::time::SystemTime::now() - std::time::Duration::from_secs(100_000);
        for i in 0..CANDIDATES + 50 {
            // The names are in another order than the times.
            let file = std::fs::File::create(project.join(format!("{}.jsonl", i * 7 % 450)));
            let time = start + std::time::Duration::from_secs(i as u64);
            file.unwrap().set_modified(time).unwrap();
        }
        let kept: Vec<_> = files(home.path())
            .into_iter()
            .map(|(_, path)| path.file_stem().unwrap().to_str().unwrap().to_owned())
            .collect();
        let expected: Vec<_> = (0..CANDIDATES + 50)
            .rev()
            .take(super::super::PER_STORE)
            .map(|i| (i * 7 % 450).to_string())
            .collect();
        assert_eq!(kept, expected);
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
        let store = (
            super::super::AccountRef::from_slot(hl_core::AccountSlot::ClaudeMain),
            home.path().to_owned(),
        );
        let found = scan(&SessionLogs::new(&store, files), None);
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
}

use super::{
    AccountRef, Builder, FileFingerprint, Found, HeaderScanCache, Source, lines,
    parallel_filter_map, scan_header, tail_values, text_of, title_from,
};
use serde_json::Value;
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
    let len = std::fs::metadata(path)
        .map_err(|error| format!("{}: {error}", path.display()))?
        .len();
    if len > super::LOAD_TAIL_BYTES
        && let Some(values) = tail_values(path, markers)?
    {
        let builder = build(values);
        if builder.enough() {
            return Ok(builder);
        }
    }
    Ok(build(lines::<Value>(path, markers)?))
}

pub(super) fn build(entries: impl IntoIterator<Item = Value>) -> Builder {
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

#[cfg(test)]
mod tests {
    use super::*;
    use hl_core::AgentEvent;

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
}

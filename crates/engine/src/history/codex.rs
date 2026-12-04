use super::{
    AccountRef, Builder, FileFingerprint, Found, HeaderScanCache, Source, lines,
    parallel_filter_map, scan_header, tail_values, text_of, title_from, user_text,
};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub(super) fn scan(
    account: &AccountRef,
    home: &Path,
    limit: usize,
    cache: Option<&HeaderScanCache>,
) -> Vec<Found> {
    let names = thread_names(home);
    let mut files = Vec::new();
    collect(&home.join("sessions"), 0, &mut files);
    files.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    files.truncate(limit);
    parallel_filter_map(&files, |path| {
        let fingerprint = FileFingerprint::at(path)?;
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
            account: account.clone(),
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

fn collect(dir: &Path, depth: usize, files: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_dir = entry.file_type().map_or_else(
            |_| path.is_dir(),
            |kind| kind.is_dir() || (kind.is_symlink() && path.is_dir()),
        );
        if is_dir && depth < 4 {
            collect(&path, depth + 1, files);
        } else if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(".jsonl"))
        {
            files.push(path);
        }
    }
}

fn thread_names(home: &Path) -> HashMap<String, String> {
    let mut names = HashMap::new();
    scan_header(&home.join("session_index.jsonl"), |line| {
        if let Ok(entry) = serde_json::from_str::<Value>(line)
            && let Some(name) = entry["thread_name"].as_str().map(str::trim)
            && let Some(id) = entry["id"].as_str()
            && !name.is_empty()
        {
            names.insert(id.to_owned(), name.to_owned());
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
            || line.contains("\"turn_context\"")
            || line.contains("\"response_item\"")
            || !line.contains("\"type\"");
        if relevant && let Ok(entry) = serde_json::from_str::<Value>(line) {
            let payload = &entry["payload"];
            match entry["type"].as_str() {
                Some("session_meta") => {
                    id = payload["id"].as_str().map(str::to_owned);
                    cwd = payload["cwd"].as_str().map(PathBuf::from);
                }
                None if id.is_none() => id = entry["id"].as_str().map(str::to_owned),
                Some("turn_context") if cwd.is_none() => {
                    cwd = payload["cwd"].as_str().map(PathBuf::from);
                }
                Some("response_item")
                    if title.is_none()
                        && payload["type"] == "message"
                        && payload["role"] == "user" =>
                {
                    title = title_from(&text_of(&payload["content"]));
                }
                _ => {}
            }
        }
        read < 400 && !(id.is_some() && cwd.is_some() && title.is_some())
    });
    Some((id?, cwd?, title))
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
    for entry in lines(path, &["\"turn_context\"", "\"response_item\""])? {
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

pub(super) fn load(path: &Path) -> Result<Builder, String> {
    let markers = &["\"response_item\""];
    if let Some(values) = tail_values(path, markers)? {
        let builder = build(values);
        if builder.enough() {
            return Ok(builder);
        }
    }
    Ok(build(lines(path, markers)?))
}

pub(super) fn build(entries: impl IntoIterator<Item = Value>) -> Builder {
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

#[cfg(test)]
mod tests {
    use super::*;
    use hl_core::AgentEvent;
    use std::io::Write;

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
        let found = scan(
            &AccountRef::from_slot(hl_core::AccountSlot::CodexAlt),
            home.path(),
            10,
            None,
        );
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

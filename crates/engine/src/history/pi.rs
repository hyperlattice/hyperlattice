use super::{
    AccountRef, Builder, CachedHeader, FileFingerprint, Found, HeaderScanCache, Source,
    collect_fingerprint_tree, lines, parallel_filter_map, scan_header, title_from,
};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub(super) fn scan(
    account: &AccountRef,
    dir: &Path,
    limit: usize,
    cache: Option<&HeaderScanCache>,
) -> Vec<Found> {
    let mut files = Vec::new();
    collect_fingerprint_tree(dir, 0, 1, &mut files, &|name| name.ends_with(".jsonl"));
    let mut candidates: Vec<_> = files
        .into_iter()
        .filter_map(|path| Some((FileFingerprint::at(&path)?, path)))
        .collect();
    candidates.sort_by_key(|(stamp, _)| std::cmp::Reverse(stamp.modified_key()));
    candidates.truncate(limit);
    parallel_filter_map(&candidates, |(stamp, path)| {
        let key = format!("pi:{}", path.display());
        let (native_id, cwd, title) = match cache.and_then(|cache| cache.get(&key, *stamp)) {
            Some(CachedHeader::Pi { id, cwd, title }) => (id, cwd, title),
            _ => {
                let (id, cwd, title) = header(path)?;
                if let Some(cache) = cache {
                    cache.insert(
                        key,
                        *stamp,
                        CachedHeader::Pi {
                            id: id.clone(),
                            cwd: cwd.clone(),
                            title: title.clone(),
                        },
                    );
                }
                (id, cwd, title)
            }
        };
        Some(Found {
            account: account.clone(),
            source: Source::Pi(path.clone()),
            native_id,
            title,
            cwd,
            updated_at: stamp.time(),
        })
    })
}

fn header(path: &Path) -> Option<(String, PathBuf, String)> {
    let mut session = None;
    let mut title = None;
    scan_header(path, |line| {
        // A /name command can follow the opening prompt.
        if title.is_some() && !line.contains("\"session_info\"") {
            return true;
        }
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            return true;
        };
        match entry["type"].as_str() {
            Some("session") => {
                if let (Some(id), Some(cwd)) = (entry["id"].as_str(), entry["cwd"].as_str())
                    && !id.is_empty()
                    && !cwd.is_empty()
                {
                    session = Some((id.to_owned(), PathBuf::from(cwd)));
                }
            }
            Some("session_info") => title = entry["name"].as_str().and_then(title_from),
            Some("message") if entry["message"]["role"] == "user" && title.is_none() => {
                title = title_from(&text(&entry["message"]["content"]));
            }
            _ => {}
        }
        true
    });
    let (id, cwd) = session?;
    Some((id, cwd, title.unwrap_or_else(|| "Pi session".into())))
}

pub(super) fn text(content: &Value) -> String {
    if let Some(text) = content.as_str() {
        return text.to_owned();
    }
    content
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    id: String,
    parent_id: Option<String>,
    #[serde(rename = "type")]
    kind: String,
}

pub(super) fn load(path: &Path, outputs: bool) -> Result<Builder, String> {
    // A branch switch can jump back arbitrarily far. Keep only links on the first
    // pass, then decode messages on the current branch in chronological order.
    let mut parents = HashMap::new();
    let mut leaf = None;
    for entry in lines::<Entry>(path, &["\"type\""])? {
        if entry.kind != "session" {
            leaf = Some(entry.id.clone());
            parents.insert(entry.id, entry.parent_id);
        }
    }
    let mut branch = std::collections::HashSet::new();
    while let Some(id) = leaf {
        leaf = parents.remove(&id).flatten();
        branch.insert(id);
    }
    let mut builder = Builder::default();
    for entry in lines::<Value>(path, &["\"message\""])? {
        if entry["type"] != "message" || !entry["id"].as_str().is_some_and(|id| branch.contains(id))
        {
            continue;
        }
        let message = &entry["message"];
        let content = &message["content"];
        match message["role"].as_str() {
            Some("user") => builder.user(&text(content)),
            Some("assistant") => {
                if let Some(body) = content.as_str() {
                    builder.assistant(body);
                }
                for block in content.as_array().into_iter().flatten() {
                    match block["type"].as_str() {
                        Some("text") => {
                            builder.assistant(block["text"].as_str().unwrap_or_default())
                        }
                        Some("thinking") => {
                            builder.thought(block["thinking"].as_str().unwrap_or_default())
                        }
                        Some("toolCall") => {
                            if let (Some(id), Some(name)) =
                                (block["id"].as_str(), block["name"].as_str())
                            {
                                builder.tool(id, name, &block["arguments"]);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Some("toolResult") if outputs => {
                if let Some(id) = message["toolCallId"].as_str() {
                    builder.output(id, &text(content));
                }
            }
            _ => {}
        }
    }
    Ok(builder)
}

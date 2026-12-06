use crate::prefs::Prefs;
use eyre::{Result, bail};
use hl_core::SessionId;
use std::collections::BTreeMap;
use std::path::Path;

const MAX_TAG_LEN: usize = 24;

pub fn normalize_tag(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('#').trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut normalized = String::new();
    let mut prev_dash = false;
    for ch in trimmed.chars() {
        if ch.is_whitespace() {
            if !normalized.is_empty() && !prev_dash {
                normalized.push('-');
                prev_dash = true;
            }
            continue;
        }
        for lower in ch.to_lowercase() {
            if lower.is_alphanumeric() || matches!(lower, '-' | '_' | '/' | '.') {
                normalized.push(lower);
                prev_dash = lower == '-';
            }
        }
    }
    while normalized.ends_with('-') {
        normalized.pop();
    }
    if normalized.is_empty() || normalized.chars().count() > MAX_TAG_LEN {
        return None;
    }
    Some(normalized)
}

fn prefs_path(data: &Path) -> std::path::PathBuf {
    data.join("prefs.toml")
}

pub fn load(data: &Path) -> BTreeMap<SessionId, Vec<String>> {
    Prefs::load(&prefs_path(data))
        .session_tags
        .into_iter()
        .filter_map(|(session, tags)| {
            let mut tags: Vec<String> = tags.iter().filter_map(|tag| normalize_tag(tag)).collect();
            tags.sort();
            tags.dedup();
            (!tags.is_empty()).then_some((session, tags))
        })
        .collect()
}

fn save(data: &Path, tags: &BTreeMap<SessionId, Vec<String>>) -> Result<()> {
    let path = prefs_path(data);
    let mut prefs = Prefs::load(&path);
    prefs.session_tags = tags.clone();
    prefs.save(&path)?;
    Ok(())
}

pub fn add(data: &Path, session: SessionId, tag: &str) -> Result<bool> {
    let Some(tag) = normalize_tag(tag) else {
        bail!("tags must be at most 24 letters, numbers, dots, dashes, slashes, or underscores");
    };
    let mut tags = load(data);
    let entry = tags.entry(session).or_default();
    if entry.contains(&tag) {
        return Ok(false);
    }
    entry.push(tag);
    entry.sort();
    save(data, &tags)?;
    Ok(true)
}

pub fn remove(data: &Path, session: SessionId, tag: &str) -> Result<bool> {
    let Some(tag) = normalize_tag(tag) else {
        bail!("tags must be at most 24 letters, numbers, dots, dashes, slashes, or underscores");
    };
    let mut tags = load(data);
    let Some(entry) = tags.get_mut(&session) else {
        return Ok(false);
    };
    let before = entry.len();
    entry.retain(|existing| existing != &tag);
    if entry.len() == before {
        return Ok(false);
    }
    if entry.is_empty() {
        tags.remove(&session);
    }
    save(data, &tags)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_round_trip_through_shared_preferences() {
        let dir = tempfile::tempdir().unwrap();
        let session = SessionId::random();
        assert!(add(dir.path(), session, " #Bug Fix ").unwrap());
        assert!(!add(dir.path(), session, "bug-fix").unwrap());
        assert_eq!(load(dir.path())[&session], vec!["bug-fix"]);
        assert!(remove(dir.path(), session, "BUG FIX").unwrap());
        assert!(!remove(dir.path(), session, "bug-fix").unwrap());
        assert!(load(dir.path()).is_empty());
        assert!(normalize_tag(&"a".repeat(25)).is_none());
    }
}

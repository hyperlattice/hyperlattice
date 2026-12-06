use crate::transcript::CompressedText;
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

pub const MAX_ENTRIES: usize = 1000;
pub const MAX_ENTRY_BYTES: usize = 16 * 1024;
pub const MAX_FILE_BYTES: u64 = 512 * 1024;

#[derive(Serialize, Deserialize)]
struct Line {
    text: String,
}

pub fn should_save(input: &str) -> bool {
    !input.starts_with(char::is_whitespace)
        && !input.trim().is_empty()
        && input.trim().len() <= MAX_ENTRY_BYTES
}

fn same_history_text(left: &CompressedText, right: &CompressedText) -> bool {
    match (left, right) {
        (CompressedText::Inline(left), CompressedText::Inline(right)) => left == right,
        (
            CompressedText::Compressed {
                data: left_data,
                uncompressed_len: left_len,
            },
            CompressedText::Compressed {
                data: right_data,
                uncompressed_len: right_len,
            },
        ) => left_len == right_len && left_data == right_data,
        // History entries are only built by the deterministic constructor above,
        // so equal text never has mixed representations here.
        _ => false,
    }
}

pub(crate) fn remember_entry(entries: &mut VecDeque<CompressedText>, text: CompressedText) {
    entries.retain(|entry| !same_history_text(entry, &text));
    entries.push_back(text);
    while entries.len() > MAX_ENTRIES {
        entries.pop_front();
    }
}

pub fn remember(entries: &mut VecDeque<CompressedText>, text: &str) {
    remember_entry(entries, CompressedText::new(text.to_owned()));
}

pub fn load(path: &Path) -> Vec<String> {
    let Ok(mut file) = File::open(path) else {
        return Vec::new();
    };
    let len = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    let start = len.saturating_sub(MAX_FILE_BYTES);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    let mut body = bytes.as_slice();
    if start > 0 {
        body = match body.iter().position(|byte| *byte == b'\n') {
            Some(newline) => &body[newline + 1..],
            None => &[],
        };
    }
    let parsed: Vec<String> = String::from_utf8_lossy(body)
        .lines()
        .filter_map(|line| serde_json::from_str::<Line>(line).ok())
        .map(|line| line.text)
        .filter(|text| !text.trim().is_empty() && text.len() <= MAX_ENTRY_BYTES)
        .collect();
    let mut seen = HashSet::new();
    let mut newest_first: Vec<String> = parsed
        .into_iter()
        .rev()
        .filter(|text| seen.insert(text.clone()))
        .take(MAX_ENTRIES)
        .collect();
    newest_first.reverse();
    newest_first
}

pub fn append(path: &Path, text: &str) -> io::Result<()> {
    if text.trim().is_empty() || text.len() > MAX_ENTRY_BYTES {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = private_append(path)?;
    let len = file.metadata()?.len();
    let mut line = String::new();
    if len > 0 {
        let mut last = [0u8];
        file.seek(SeekFrom::Start(len - 1))?;
        file.read_exact(&mut last)?;
        if last[0] != b'\n' {
            line.push('\n');
        }
    }
    line.push_str(&serde_json::to_string(&Line {
        text: text.to_owned(),
    })?);
    line.push('\n');
    file.write_all(line.as_bytes())?;
    file.sync_data()?;
    if file.metadata()?.len() > MAX_FILE_BYTES {
        compact(path)?;
    }
    Ok(())
}

pub fn clear(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn compact(path: &Path) -> io::Result<()> {
    let entries = load(path);
    let budget = MAX_FILE_BYTES * 3 / 4;
    let mut kept = Vec::new();
    let mut used = 0u64;
    for text in entries.iter().rev() {
        let mut line = serde_json::to_string(&Line { text: text.clone() })?;
        line.push('\n');
        used += line.len() as u64;
        if used > budget {
            break;
        }
        kept.push(line);
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Prompt history path has no parent"))?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    for line in kept.iter().rev() {
        file.write_all(line.as_bytes())?;
    }
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(unix)]
fn private_append(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    let permissions = file.metadata()?.permissions();
    if permissions.mode() & 0o077 != 0 {
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

#[cfg(not(unix))]
fn private_append(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prompt-history.jsonl");
        (dir, path)
    }

    #[test]
    fn prompts_survive_a_restart_newest_last_without_duplicates() {
        let (_dir, path) = temp_path();
        append(&path, "first").unwrap();
        append(&path, "second\nwith two lines").unwrap();
        append(&path, "first").unwrap();
        assert_eq!(load(&path), vec!["second\nwith two lines", "first"]);
    }

    #[test]
    fn a_missing_or_corrupt_file_loads_what_it_can() {
        let (_dir, path) = temp_path();
        assert!(load(&path).is_empty());
        std::fs::write(&path, "{\"text\":\"kept\"}\nnot json\n{\"text\":").unwrap();
        assert_eq!(load(&path), vec!["kept"]);
    }

    #[test]
    fn a_torn_last_line_does_not_swallow_the_next_prompt() {
        let (_dir, path) = temp_path();
        std::fs::write(&path, "{\"text\":\"kept\"}\n{\"text\":\"tor").unwrap();
        append(&path, "after the crash").unwrap();
        assert_eq!(load(&path), vec!["kept", "after the crash"]);
    }

    #[test]
    fn the_file_and_the_loaded_list_stay_bounded() {
        let (_dir, path) = temp_path();
        let filler = "x".repeat(MAX_ENTRY_BYTES - 16);
        for index in 0..80 {
            append(&path, &format!("{index:04} {filler}")).unwrap();
        }
        assert!(std::fs::metadata(&path).unwrap().len() <= MAX_FILE_BYTES);
        let loaded = load(&path);
        assert!(loaded.last().unwrap().starts_with("0079 "));
        assert!(!loaded.iter().any(|text| text.starts_with("0000 ")));

        let (_dir, path) = temp_path();
        let lines: String = (0..MAX_ENTRIES + 50)
            .map(|index| format!("{{\"text\":\"p{index}\"}}\n"))
            .collect();
        std::fs::write(&path, lines).unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.len(), MAX_ENTRIES);
        assert_eq!(loaded.first().unwrap(), "p50");
        assert_eq!(loaded.last().unwrap(), &format!("p{}", MAX_ENTRIES + 49));
    }

    #[test]
    fn oversized_blank_and_space_prefixed_prompts_are_not_saved() {
        assert!(should_save("fix the build"));
        assert!(!should_save(" secret token"));
        assert!(!should_save("   "));
        assert!(!should_save(&"y".repeat(MAX_ENTRY_BYTES + 1)));
        let (_dir, path) = temp_path();
        append(&path, &"y".repeat(MAX_ENTRY_BYTES + 1)).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn clearing_removes_the_file() {
        let (_dir, path) = temp_path();
        append(&path, "private").unwrap();
        clear(&path).unwrap();
        assert!(load(&path).is_empty());
        clear(&path).unwrap();
    }

    #[test]
    fn remembering_moves_repeats_to_the_end_and_caps_the_list() {
        let mut entries = VecDeque::new();
        for index in 0..MAX_ENTRIES + 5 {
            remember(&mut entries, &format!("p{index}"));
        }
        remember(&mut entries, "p10");
        assert_eq!(entries.len(), MAX_ENTRIES);
        assert_eq!(entries.back().unwrap().text(), "p10");
        assert_eq!(
            entries.iter().filter(|text| text.text() == "p10").count(),
            1
        );
    }

    #[test]
    fn mixed_compressed_and_inline_history_still_moves_repeats_to_the_end() {
        let compressed = "repeatable saved diagnostic\n".repeat(240);
        let mut entries = VecDeque::new();
        remember(&mut entries, &compressed);
        remember(&mut entries, "short prompt");
        remember(&mut entries, &compressed);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries.front().unwrap().text(), "short prompt");
        assert_eq!(entries.back().unwrap().text(), compressed);
    }

    #[test]
    fn large_saved_prompts_are_compressed_in_memory() {
        let prompt = "saved diagnostic context\n".repeat(240);
        let mut entries = VecDeque::new();
        remember(&mut entries, &prompt);
        let saved = entries.back().unwrap();
        assert!(saved.compressed_len().is_some());
        assert!(saved.memory_bytes() < prompt.len() / 2);
        assert_eq!(saved.text(), prompt);
    }

    #[cfg(unix)]
    #[test]
    fn the_file_is_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, path) = temp_path();
        std::fs::write(&path, "").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        append(&path, "private").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

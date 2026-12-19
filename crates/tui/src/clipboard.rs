use chrono::{DateTime, Utc};
use hl_core::{Attachment, fold_search_text};
use image::{ColorType, ImageEncoder, codecs::png::PngEncoder};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const SSH: &str = "ssh";

pub const HISTORY_LIMIT: usize = 200;
pub const MAX_HISTORY_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_HISTORY_ENTRY_BYTES: usize = 1024 * 1024;
pub const LARGE_PASTE_BYTES: usize = 32 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Clip {
    Text(String),
    Image(Attachment),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardEntry {
    pub id: String,
    pub created_at: DateTime<Utc>,
    pub text: String,
}

pub fn history_path(data: &Path) -> PathBuf {
    data.join("clipboard-history.jsonl")
}

pub fn store_paste(data: &Path, text: &str) -> Result<PathBuf, String> {
    let dir = data.join("paste-attachments");
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let path = dir.join(format!("paste-{}.txt", uuid::Uuid::new_v4()));
    write_private_file(&path, text)?;
    Ok(path)
}

#[cfg(unix)]
fn write_private_file(path: &Path, text: &str) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;

    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .map_err(|error| error.to_string())
}

#[cfg(not(unix))]
fn write_private_file(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|error| error.to_string())
}

pub fn single_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            pending_space = !out.is_empty();
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
    }
    out
}

pub fn load_history(path: &Path) -> Vec<ClipboardEntry> {
    let Ok(file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    BufReader::new(file)
        .split(b'\n')
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_slice(&line).ok())
        .collect()
}

pub fn record_text(data: &Path, text: &str) -> Result<Option<ClipboardEntry>, String> {
    if text.is_empty() || text.len() > MAX_HISTORY_ENTRY_BYTES {
        return Ok(None);
    }
    let path = history_path(data);
    let mut entries = load_history(&path);
    if entries.last().is_some_and(|entry| entry.text == text) {
        return Ok(None);
    }
    let entry = ClipboardEntry {
        id: uuid::Uuid::new_v4().to_string(),
        created_at: Utc::now(),
        text: text.to_owned(),
    };
    let mut total_bytes =
        entries.iter().map(|entry| entry.text.len()).sum::<usize>() + entry.text.len();
    entries.push(entry.clone());
    if entries.len() > HISTORY_LIMIT || total_bytes > MAX_HISTORY_BYTES {
        while entries.len() > HISTORY_LIMIT || total_bytes > MAX_HISTORY_BYTES {
            let removed = entries.remove(0);
            total_bytes -= removed.text.len();
        }
        write_history(&path, &entries)?;
    } else {
        append_history(&path, &entry)?;
    }
    Ok(Some(entry))
}

fn append_history(path: &Path, entry: &ClipboardEntry) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "clipboard history path has no parent".to_owned())?;
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let mut options = std::fs::OpenOptions::new();
    options.create(true).read(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    if file.metadata().map_err(|error| error.to_string())?.len() > 0 {
        let mut last = [0];
        file.seek(SeekFrom::End(-1))
            .and_then(|_| file.read_exact(&mut last))
            .map_err(|error| error.to_string())?;
        if last[0] != b'\n' {
            bytes.push(b'\n');
        }
    }
    serde_json::to_writer(&mut bytes, entry).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    file.write_all(&bytes)
        .and_then(|()| file.sync_data())
        .map_err(|error| error.to_string())
}

fn write_history(path: &Path, entries: &[ClipboardEntry]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "clipboard history path has no parent".to_owned())?;
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let mut temporary =
        tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
    for entry in entries {
        serde_json::to_writer(&mut temporary, entry).map_err(|error| error.to_string())?;
        temporary
            .write_all(b"\n")
            .map_err(|error| error.to_string())?;
    }
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| error.to_string())?;
    temporary.persist(path).map_err(|error| error.to_string())?;
    Ok(())
}

fn replace_history(data: &Path, entries: &[ClipboardEntry]) -> Result<(), String> {
    let path = history_path(data);
    if entries.is_empty() {
        if path.exists() {
            std::fs::remove_file(path).map_err(|error| error.to_string())?;
        }
    } else {
        write_history(&path, entries)?;
    }
    Ok(())
}

pub fn export_history(data: &Path, output: &Path, force: bool) -> Result<usize, String> {
    let entries = load_history(&history_path(data));
    let mut options = std::fs::OpenOptions::new();
    options
        .write(true)
        .create(true)
        .create_new(!force)
        .truncate(force);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(output)
        .map_err(|error| format!("could not create {}: {error}", output.display()))?;
    let mut writer = std::io::BufWriter::new(file);
    for entry in &entries {
        serde_json::to_writer(&mut writer, entry).map_err(|error| error.to_string())?;
        writer.write_all(b"\n").map_err(|error| error.to_string())?;
    }
    writer.flush().map_err(|error| error.to_string())?;
    writer
        .get_ref()
        .sync_all()
        .map_err(|error| error.to_string())?;
    Ok(entries.len())
}

fn retained_entry_ids(entries: Vec<&ClipboardEntry>) -> std::collections::BTreeSet<String> {
    let mut entries = entries;
    entries.sort_by_key(|entry| entry.created_at);
    let mut bytes = 0usize;
    let mut keep_start = entries.len();
    for index in (0..entries.len()).rev() {
        let next_bytes = bytes.saturating_add(entries[index].text.len());
        if entries.len() - keep_start + 1 > HISTORY_LIMIT || next_bytes > MAX_HISTORY_BYTES {
            break;
        }
        bytes = next_bytes;
        keep_start = index;
    }
    entries[keep_start..]
        .iter()
        .map(|entry| entry.id.as_str().to_owned())
        .collect()
}

fn retain_history(mut entries: Vec<ClipboardEntry>) -> Vec<ClipboardEntry> {
    entries.sort_by_key(|entry| entry.created_at);
    let mut bytes = 0usize;
    let mut keep_start = entries.len();
    for index in (0..entries.len()).rev() {
        let next_bytes = bytes.saturating_add(entries[index].text.len());
        if entries.len() - keep_start + 1 > HISTORY_LIMIT || next_bytes > MAX_HISTORY_BYTES {
            break;
        }
        bytes = next_bytes;
        keep_start = index;
    }
    entries.drain(..keep_start);
    entries
}

fn plan_import(
    existing: Vec<ClipboardEntry>,
    imported: Vec<ClipboardEntry>,
    replace: bool,
) -> (Vec<ClipboardEntry>, usize, usize, usize) {
    let imported_count = imported.len();
    let existing_ids: std::collections::BTreeSet<_> =
        existing.iter().map(|entry| entry.id.clone()).collect();
    let mut by_id = std::collections::BTreeMap::new();
    for entry in existing {
        by_id.insert(entry.id.clone(), entry);
    }
    let mut replacement_originals = std::collections::BTreeMap::new();
    let mut replacement_ids = std::collections::BTreeSet::new();
    // Resolve duplicate IDs before counting replacements. An imported entry
    // must satisfy the same limits as a paste before it can displace history.
    let mut incoming = std::collections::BTreeMap::new();
    for entry in imported {
        if entry.text.is_empty() || entry.text.len() > MAX_HISTORY_ENTRY_BYTES {
            continue;
        }
        if replace {
            incoming.insert(entry.id.clone(), entry);
        } else {
            incoming.entry(entry.id.clone()).or_insert(entry);
        }
    }
    for entry in incoming.into_values() {
        if replace {
            if let Some(original) = by_id.get(&entry.id) {
                if *original != entry {
                    replacement_originals
                        .entry(entry.id.clone())
                        .or_insert_with(|| original.clone());
                    replacement_ids.insert(entry.id.clone());
                    by_id.insert(entry.id.clone(), entry);
                }
            } else {
                by_id.insert(entry.id.clone(), entry);
            }
        } else {
            by_id.entry(entry.id.clone()).or_insert(entry);
        }
    }

    let first_ids = retained_entry_ids(by_id.values().collect());
    for id in replacement_ids.clone() {
        if !first_ids.contains(id.as_str())
            && let Some(original) = replacement_originals.get(&id)
        {
            by_id.insert(id.clone(), original.clone());
            replacement_ids.remove(&id);
        }
    }

    let entries = retain_history(by_id.into_values().collect());
    let final_ids: std::collections::BTreeSet<_> =
        entries.iter().map(|entry| entry.id.as_str()).collect();
    let added = entries
        .iter()
        .filter(|entry| !existing_ids.contains(&entry.id))
        .count();
    let replaced = replacement_ids
        .iter()
        .filter(|id| final_ids.contains(id.as_str()))
        .count();
    (
        entries,
        added,
        imported_count.saturating_sub(added + replaced),
        replaced,
    )
}

fn load_import_plan(
    data: &Path,
    input: &Path,
    replace: bool,
) -> Result<(Vec<ClipboardEntry>, usize, usize, usize), String> {
    if !input.is_file() {
        return Err(format!("{} is not a clipboard export", input.display()));
    }
    let imported = load_history(input);
    let existing = load_history(&history_path(data));
    Ok(plan_import(existing, imported, replace))
}

pub fn import_counts(
    data: &Path,
    input: &Path,
    replace: bool,
) -> Result<(usize, usize, usize), String> {
    let (_, added, skipped, replaced) = load_import_plan(data, input, replace)?;
    Ok((added, skipped, replaced))
}

pub fn import_history(
    data: &Path,
    input: &Path,
    replace: bool,
) -> Result<(usize, usize, usize), String> {
    let (entries, added, skipped, replaced) = load_import_plan(data, input, replace)?;
    replace_history(data, &entries)?;
    Ok((added, skipped, replaced))
}

pub fn remove_index(data: &Path, index: usize) -> Result<Option<ClipboardEntry>, String> {
    let mut entries = load_history(&history_path(data));
    if index == 0 || index > entries.len() {
        return Ok(None);
    }
    let entry = entries.remove(entries.len() - index);
    replace_history(data, &entries)?;
    Ok(Some(entry))
}

pub fn remove_matching(data: &Path, search: &str) -> Result<Option<ClipboardEntry>, String> {
    let needle = fold_search_text(search);
    let mut entries = load_history(&history_path(data));
    let Some(index) = entries
        .iter()
        .rposition(|entry| fold_search_text(&entry.text).contains(&needle))
    else {
        return Ok(None);
    };
    let entry = entries.remove(index);
    replace_history(data, &entries)?;
    Ok(Some(entry))
}

pub fn clear_history(data: &Path, keep: usize) -> Result<usize, String> {
    let path = history_path(data);
    let mut entries = load_history(&path);
    let keep = keep.min(entries.len());
    let removed = entries.len() - keep;
    entries.drain(..removed);
    replace_history(data, &entries)?;
    Ok(removed)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WatchReport {
    pub recorded: u64,
    pub skipped: u64,
}

pub fn clipboard_text_excluded(text: &str, exclusions: &[String]) -> bool {
    let text = fold_search_text(text);
    exclusions
        .iter()
        .any(|exclusion| text.contains(&fold_search_text(exclusion)))
}

pub fn parse_age(value: &str) -> Result<chrono::Duration, String> {
    let value = value.trim();
    let split = value
        .find(|c: char| c.is_ascii_alphabetic())
        .unwrap_or(value.len());
    let amount: i64 = value[..split]
        .trim()
        .parse()
        .map_err(|_| format!("invalid age {value}"))?;
    let unit = value[split..].trim();
    let multiplier = match unit {
        "s" | "sec" | "secs" | "second" | "seconds" => 1,
        "m" | "min" | "mins" | "minute" | "minutes" => 60,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
        "d" | "day" | "days" => 24 * 3600,
        _ => return Err(format!("invalid age unit in {value}")),
    };
    let seconds = amount
        .checked_mul(multiplier)
        .ok_or_else(|| format!("age {value} is too large"))?;
    if seconds <= 0 {
        return Err("age must be greater than zero".to_owned());
    }
    chrono::Duration::try_seconds(seconds).ok_or_else(|| format!("age {value} is too large"))
}

pub fn clear_history_before(
    data: &Path,
    cutoff: DateTime<Utc>,
    keep: usize,
) -> Result<usize, String> {
    let entries = load_history(&history_path(data));
    let mut retained: Vec<_> = entries
        .iter()
        .filter(|entry| entry.created_at >= cutoff)
        .cloned()
        .collect();
    let keep = keep.min(retained.len());
    if retained.len() > keep {
        retained.drain(..retained.len() - keep);
    }
    let removed = entries.len() - retained.len();
    replace_history(data, &retained)?;
    Ok(removed)
}

pub fn watch_system_text(
    data: &Path,
    interval: std::time::Duration,
    once: bool,
    exclusions: &[String],
    mut recorded: impl FnMut(&ClipboardEntry),
) -> Result<WatchReport, String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|error| error.to_string())?;
    let mut report = WatchReport::default();
    let mut last_excluded: Option<String> = None;
    loop {
        match clipboard.get_text() {
            Ok(text) => {
                if clipboard_text_excluded(&text, exclusions) {
                    if last_excluded.as_deref() != Some(text.as_str()) {
                        report.skipped += 1;
                    }
                    last_excluded = Some(text);
                } else {
                    last_excluded = None;
                    if let Some(entry) = record_text(data, &text)? {
                        report.recorded += 1;
                        recorded(&entry);
                    }
                }
            }
            Err(arboard::Error::ContentNotAvailable) => {}
            Err(error) => return Err(error.to_string()),
        }
        if once {
            return Ok(report);
        }
        std::thread::sleep(interval);
    }
}

fn remote_hyperlattice_command(arguments: &str) -> String {
    format!(
        "if test -x \"$HOME/.local/bin/hyperlattice\"; then \"$HOME/.local/bin/hyperlattice\" {arguments}; else hyperlattice {arguments}; fi"
    )
}

fn ssh_clipboard_command(
    destination: &str,
    port: Option<u16>,
    identity: Option<&Path>,
    remote_command: &str,
) -> Result<Command, String> {
    if destination.trim().is_empty() {
        return Err("ssh destination cannot be empty".to_owned());
    }
    let mut command = Command::new(SSH);
    command.arg("-o").arg("BatchMode=yes");
    if let Some(port) = port {
        command.arg("-p").arg(port.to_string());
    }
    if let Some(identity) = identity {
        command.arg("-i").arg(identity);
    }
    command.arg(destination).arg(remote_command);
    Ok(command)
}

pub fn send_text_ssh(
    destination: &str,
    port: Option<u16>,
    identity: Option<&Path>,
    text: &str,
) -> Result<(), String> {
    if text.is_empty() {
        return Err("clipboard text cannot be empty".to_owned());
    }
    let mut command = ssh_clipboard_command(
        destination,
        port,
        identity,
        &remote_hyperlattice_command("clipboard copy --no-system"),
    )?;
    command.stdin(Stdio::piped());
    let mut child = command.spawn().map_err(|error| error.to_string())?;
    child
        .stdin
        .as_mut()
        .ok_or_else(|| "could not open ssh input".to_owned())?
        .write_all(text.as_bytes())
        .map_err(|error| error.to_string())?;
    let output = child
        .wait_with_output()
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "remote clipboard copy failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

pub fn receive_text_ssh(
    destination: &str,
    port: Option<u16>,
    identity: Option<&Path>,
) -> Result<String, String> {
    let mut command =
        ssh_clipboard_command(destination, port, identity, "hyperlattice clipboard paste")?;
    let output = command.output().map_err(|error| error.to_string())?;
    if output.status.success() {
        let text = String::from_utf8(output.stdout).map_err(|error| error.to_string())?;
        if text.is_empty() {
            Err("remote clipboard history is empty".to_owned())
        } else {
            Ok(text)
        }
    } else {
        Err(format!(
            "remote clipboard paste failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

pub fn read() -> Result<Clip, String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|error| error.to_string())?;
    match clipboard.get_text() {
        Ok(text) => Ok(Clip::Text(text)),
        Err(arboard::Error::ContentNotAvailable) => {
            let image = clipboard.get_image().map_err(|error| error.to_string())?;
            let width = u32::try_from(image.width).map_err(|error| error.to_string())?;
            let height = u32::try_from(image.height).map_err(|error| error.to_string())?;
            let mut data = Vec::new();
            PngEncoder::new(&mut data)
                .write_image(&image.bytes, width, height, ColorType::Rgba8.into())
                .map_err(|error| error.to_string())?;
            Ok(Clip::Image(Attachment::Image {
                mime: "image/png".into(),
                data: data.into(),
            }))
        }
        Err(error) => Err(error.to_string()),
    }
}

pub fn copy_text(text: &str) -> Result<(), String> {
    arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.set_text(text.to_owned()))
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_deduplicates_bounds_and_survives_a_reload() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        assert!(record_text(data, "first").unwrap().is_some());
        assert!(record_text(data, "first").unwrap().is_none());
        assert!(record_text(data, "second").unwrap().is_some());
        let entries = load_history(&history_path(data));
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].text, "first");
        assert_eq!(entries[1].text, "second");
    }

    #[test]
    fn history_keeps_only_the_newest_entries() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..HISTORY_LIMIT + 5 {
            record_text(dir.path(), &format!("entry {index}")).unwrap();
        }
        let entries = load_history(&history_path(dir.path()));
        assert_eq!(entries.len(), HISTORY_LIMIT);
        assert_eq!(entries.first().unwrap().text, "entry 5");
        assert_eq!(
            entries.last().unwrap().text,
            format!("entry {}", HISTORY_LIMIT + 4)
        );
    }

    #[test]
    fn single_line_normalizes_whitespace_without_word_vectors() {
        assert_eq!(
            single_line("  alpha\n\t beta   gamma  "),
            "alpha beta gamma"
        );
        assert_eq!(single_line("\n\t"), "");
    }

    #[test]
    fn clipboard_exclusions_are_case_insensitive() {
        let exclusions = vec!["PRIVATE".to_owned(), "token".to_owned()];
        assert!(clipboard_text_excluded("a private note", &exclusions));
        assert!(clipboard_text_excluded(" bearer TOKEN value", &exclusions));
        assert!(!clipboard_text_excluded("ordinary note", &exclusions));
        assert!(!clipboard_text_excluded("token", &[]));
    }

    #[test]
    fn age_cleanup_removes_old_entries_and_preserves_requested_newest() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let now = Utc::now();
        let entries = vec![
            ClipboardEntry {
                id: "old".into(),
                created_at: now - chrono::Duration::days(8),
                text: "old".into(),
            },
            ClipboardEntry {
                id: "middle".into(),
                created_at: now - chrono::Duration::days(2),
                text: "middle".into(),
            },
            ClipboardEntry {
                id: "new".into(),
                created_at: now,
                text: "new".into(),
            },
        ];
        write_history(&history_path(data), &entries).unwrap();
        let removed = clear_history_before(data, now - chrono::Duration::days(7), 1).unwrap();
        assert_eq!(removed, 2);
        let entries = load_history(&history_path(data));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, "new");
        assert_eq!(parse_age("7d").unwrap(), chrono::Duration::days(7));
        assert!(parse_age("0d").is_err());
    }

    #[test]
    fn age_cleanup_without_a_keep_limit_retains_all_new_entries() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let now = Utc::now();
        let entries = vec![
            ClipboardEntry {
                id: "old".into(),
                created_at: now - chrono::Duration::days(8),
                text: "old".into(),
            },
            ClipboardEntry {
                id: "new".into(),
                created_at: now,
                text: "new".into(),
            },
        ];
        write_history(&history_path(data), &entries).unwrap();
        assert_eq!(
            clear_history_before(data, now - chrono::Duration::days(7), usize::MAX).unwrap(),
            1
        );
        assert_eq!(load_history(&history_path(data)).len(), 1);
    }

    #[test]
    fn import_preview_counts_only_entries_retained_after_limits() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let input = dir.path().join("export.jsonl");
        let now = Utc::now();
        let existing: Vec<_> = (0..HISTORY_LIMIT)
            .map(|index| ClipboardEntry {
                id: format!("existing-{index}"),
                created_at: now + chrono::Duration::seconds(index as i64),
                text: format!("existing {index}"),
            })
            .collect();
        write_history(&history_path(&data), &existing).unwrap();
        write_history(
            &input,
            &[ClipboardEntry {
                id: "older-import".into(),
                created_at: now - chrono::Duration::seconds(1),
                text: "older import".into(),
            }],
        )
        .unwrap();

        assert_eq!(import_counts(&data, &input, false).unwrap(), (0, 1, 0));
        assert_eq!(import_history(&data, &input, false).unwrap(), (0, 1, 0));
        let entries = load_history(&history_path(&data));
        assert_eq!(entries.len(), HISTORY_LIMIT);
        assert!(entries.iter().all(|entry| entry.id != "older-import"));
    }

    #[test]
    fn oversized_replacement_preserves_the_original_entry() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let input = dir.path().join("backup.jsonl");
        let now = Utc::now();
        let target = "x".repeat(512 * 1024);
        let filler_1m = "y".repeat(1024 * 1024);
        let filler_512k = "z".repeat(512 * 1024);
        let mut entries = vec![ClipboardEntry {
            id: "target".into(),
            created_at: now,
            text: target.clone(),
        }];
        for index in 0..15 {
            entries.push(ClipboardEntry {
                id: format!("large-{index}"),
                created_at: now + chrono::Duration::seconds(index + 1),
                text: filler_1m.clone(),
            });
        }
        entries.push(ClipboardEntry {
            id: "small".into(),
            created_at: now + chrono::Duration::seconds(16),
            text: filler_512k,
        });
        assert_eq!(
            entries.iter().map(|entry| entry.text.len()).sum::<usize>(),
            MAX_HISTORY_BYTES
        );
        write_history(&history_path(&data), &entries).unwrap();
        write_history(
            &input,
            &[ClipboardEntry {
                id: "target".into(),
                created_at: now,
                text: "r".repeat(768 * 1024),
            }],
        )
        .unwrap();

        assert_eq!(import_counts(&data, &input, true).unwrap(), (0, 1, 0));
        assert_eq!(import_history(&data, &input, true).unwrap(), (0, 1, 0));
        let entries = load_history(&history_path(&data));
        let target_entry = entries
            .iter()
            .find(|entry| entry.id == "target")
            .expect("original target entry should be retained");
        assert_eq!(target_entry.text, target);
    }

    #[cfg(unix)]
    #[test]
    fn stored_pastes_are_private_to_the_owner() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = store_paste(dir.path(), "sensitive paste").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "sensitive paste");
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn accent_and_curly_apostrophe_search_matches_entries() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        write_history(
            &history_path(&data),
            &[ClipboardEntry {
                id: "accented".into(),
                created_at: Utc::now(),
                text: "Créer l’atelier".into(),
            }],
        )
        .unwrap();
        assert!(remove_matching(&data, "creer l'atelier").unwrap().is_some());
    }

    #[test]
    fn import_counts_unique_new_ids_once_and_skips_oversized_entries() {
        let entry = ClipboardEntry {
            id: "a".into(),
            created_at: Utc::now(),
            text: "one".into(),
        };
        let mut updated = entry.clone();
        updated.text = "two".into();
        let huge = ClipboardEntry {
            id: "b".into(),
            created_at: Utc::now(),
            text: "x".repeat(MAX_HISTORY_ENTRY_BYTES + 1),
        };
        let (entries, added, skipped, replaced) =
            plan_import(vec![], vec![entry, updated.clone(), huge], true);
        assert_eq!((added, skipped, replaced), (1, 2, 0));
        assert_eq!(entries, [updated]);
    }

    #[test]
    fn clipboard_append_recovers_after_invalid_bytes_and_missing_newline() {
        let dir = tempfile::tempdir().unwrap();
        let path = history_path(dir.path());
        let first = record_text(dir.path(), "first").unwrap().unwrap();
        let mut bytes = b"\xff\n".to_vec();
        bytes.extend(serde_json::to_vec(&first).unwrap());
        std::fs::write(&path, bytes).unwrap();
        let second = record_text(dir.path(), "second").unwrap().unwrap();
        assert_eq!(load_history(&path), [first, second]);
    }

    #[cfg(unix)]
    #[test]
    fn new_history_and_export_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        record_text(dir.path(), "private").unwrap();
        let output = dir.path().join("export");
        export_history(dir.path(), &output, false).unwrap();
        assert!(export_history(dir.path(), &output, false).is_err());
        for file in [history_path(dir.path()), output] {
            assert_eq!(
                std::fs::metadata(file).unwrap().permissions().mode() & 0o077,
                0
            );
        }
    }

    #[test]
    fn malformed_history_lines_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = history_path(dir.path());
        std::fs::write(&path, "not json\n").unwrap();
        assert!(load_history(&path).is_empty());
    }
}

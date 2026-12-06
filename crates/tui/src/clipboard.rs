use base64::{Engine as _, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use hl_core::Attachment;
use image::{ColorType, ImageEncoder, codecs::png::PngEncoder};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read, Seek as _, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const SSH: &str = "ssh";

pub const HISTORY_LIMIT: usize = 200;
pub const MAX_HISTORY_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_HISTORY_ENTRY_BYTES: usize = 1024 * 1024;
pub const MAX_HISTORY_IMAGE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Clip {
    Text(String),
    Image(Attachment),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardEntry {
    pub id: String,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ingested_at: Option<DateTime<Utc>>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
}

pub fn history_path(data: &Path) -> PathBuf {
    data.join("clipboard-history.jsonl")
}

pub fn load_history(path: &Path) -> Vec<ClipboardEntry> {
    let Ok(file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_str(&line).ok())
        .collect()
}

fn entry_size(entry: &ClipboardEntry) -> usize {
    entry.text.len() + entry.data.as_deref().map_or(0, str::len)
}

fn store_entry(data: &Path, entry: ClipboardEntry) -> Result<Option<ClipboardEntry>, String> {
    let path = history_path(data);
    let mut entries = load_history(&path);
    if entries.last().is_some_and(|last| {
        last.text == entry.text && last.mime == entry.mime && last.data == entry.data
    }) {
        return Ok(None);
    }
    entries.push(entry.clone());
    let mut total_bytes: usize = entries.iter().map(entry_size).sum();
    if entries.len() > HISTORY_LIMIT || total_bytes > MAX_HISTORY_BYTES {
        let mut remove = 0usize;
        while entries.len() - remove > HISTORY_LIMIT || total_bytes > MAX_HISTORY_BYTES {
            total_bytes = total_bytes.saturating_sub(entry_size(&entries[remove]));
            remove += 1;
        }
        entries.drain(..remove);
        write_history(&path, &entries)?;
    } else {
        append_history(&path, &entry)?;
    }
    Ok(Some(entry))
}

pub fn record_text(data: &Path, text: &str) -> Result<Option<ClipboardEntry>, String> {
    if text.is_empty() || text.len() > MAX_HISTORY_ENTRY_BYTES {
        return Ok(None);
    }
    let now = Utc::now();
    store_entry(
        data,
        ClipboardEntry {
            id: uuid::Uuid::new_v4().to_string(),
            created_at: now,
            ingested_at: Some(now),
            text: text.to_owned(),
            mime: None,
            data: None,
        },
    )
}

pub fn record_image(
    data: &Path,
    bytes: &[u8],
    mime: &str,
) -> Result<Option<ClipboardEntry>, String> {
    if bytes.is_empty() {
        return Ok(None);
    }
    if bytes.len().div_ceil(3) * 4 > MAX_HISTORY_IMAGE_BYTES {
        return Ok(None);
    }
    let encoded = STANDARD.encode(bytes);
    let now = Utc::now();
    store_entry(
        data,
        ClipboardEntry {
            id: uuid::Uuid::new_v4().to_string(),
            created_at: now,
            ingested_at: Some(now),
            text: format!("[{mime} image, {} bytes]", bytes.len()),
            mime: Some(mime.to_owned()),
            data: Some(encoded),
        },
    )
}

pub fn record_file(
    data: &Path,
    bytes: &[u8],
    mime: &str,
    name: &str,
) -> Result<Option<ClipboardEntry>, String> {
    let encoded_len = bytes.len().div_ceil(3) * 4;
    if encoded_len > MAX_HISTORY_IMAGE_BYTES {
        return Err(format!(
            "file is too large for clipboard history ({encoded_len} encoded bytes, limit {MAX_HISTORY_IMAGE_BYTES})"
        ));
    }
    let encoded = STANDARD.encode(bytes);
    let now = Utc::now();
    store_entry(
        data,
        ClipboardEntry {
            id: uuid::Uuid::new_v4().to_string(),
            created_at: now,
            ingested_at: Some(now),
            text: format!("[{mime} file {name}, {} bytes]", bytes.len()),
            mime: Some(mime.to_owned()),
            data: Some(encoded),
        },
    )
}

pub fn entry_data_bytes(entry: &ClipboardEntry) -> Result<Option<Vec<u8>>, String> {
    let Some(data) = &entry.data else {
        return Ok(None);
    };
    STANDARD
        .decode(data)
        .map(Some)
        .map_err(|error| format!("clipboard image data is invalid: {error}"))
}

pub fn decode_png(bytes: &[u8]) -> Result<(usize, usize, Vec<u8>), String> {
    let image = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .map_err(|error| error.to_string())?
        .to_rgba8();
    let width = image.width() as usize;
    let height = image.height() as usize;
    Ok((width, height, image.into_raw()))
}

pub fn copy_image(bytes: &[u8]) -> Result<(), String> {
    let (width, height, rgba) = decode_png(bytes)?;
    let mut clipboard = arboard::Clipboard::new().map_err(|error| error.to_string())?;
    clipboard
        .set_image(arboard::ImageData {
            width,
            height,
            bytes: std::borrow::Cow::Owned(rgba),
        })
        .map_err(|error| error.to_string())
}

fn append_history(path: &Path, entry: &ClipboardEntry) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "clipboard history path has no parent".to_owned())?;
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let mut bytes = serde_json::to_vec(entry).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| error.to_string())?;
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

pub fn parse_timestamp(value: &str) -> Result<DateTime<Utc>, String> {
    DateTime::parse_from_rfc3339(value)
        .map(|timestamp| timestamp.with_timezone(&Utc))
        .map_err(|_| format!("invalid RFC3339 timestamp {value:?}"))
}

pub fn export_history_writer_since(
    data: &Path,
    mut writer: impl Write,
    since: Option<DateTime<Utc>>,
) -> Result<(usize, Option<DateTime<Utc>>), String> {
    let path = history_path(data);
    let Ok(file) = std::fs::File::open(path) else {
        return Ok((0, None));
    };
    let mut count = 0;
    let mut newest = None;
    for line in BufReader::new(file).lines() {
        let line = line.map_err(|error| error.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<ClipboardEntry>(&line) else {
            continue;
        };
        let synced_at = entry.ingested_at.unwrap_or(entry.created_at);
        if since.is_some_and(|since| synced_at <= since) {
            continue;
        }
        newest = Some(newest.map_or(synced_at, |newest: DateTime<Utc>| newest.max(synced_at)));
        writer
            .write_all(line.as_bytes())
            .map_err(|error| error.to_string())?;
        writer.write_all(b"\n").map_err(|error| error.to_string())?;
        count += 1;
    }
    writer.flush().map_err(|error| error.to_string())?;
    Ok((count, newest))
}

pub fn export_history_writer(data: &Path, writer: impl Write) -> Result<usize, String> {
    export_history_writer_since(data, writer, None).map(|(count, _)| count)
}

pub fn export_history_text(data: &Path) -> Result<(String, usize), String> {
    let mut payload = Vec::new();
    let count = export_history_writer(data, &mut payload)?;
    let payload = String::from_utf8(payload).map_err(|error| error.to_string())?;
    Ok((payload, count))
}

#[derive(Default, Serialize, Deserialize)]
struct ClipboardSyncState {
    sent: std::collections::BTreeMap<String, DateTime<Utc>>,
    received: std::collections::BTreeMap<String, DateTime<Utc>>,
}

fn sync_state_path(data: &Path) -> PathBuf {
    data.join("clipboard-sync-state.json")
}

fn load_sync_state(data: &Path) -> ClipboardSyncState {
    std::fs::read(sync_state_path(data))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_sync_state(data: &Path, state: &ClipboardSyncState) -> Result<(), String> {
    let path = sync_state_path(data);
    let parent = path
        .parent()
        .ok_or_else(|| "clipboard sync state path has no parent".to_owned())?;
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let mut temporary =
        tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
    serde_json::to_writer(&mut temporary, state).map_err(|error| error.to_string())?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| error.to_string())?;
    temporary.persist(path).map_err(|error| error.to_string())?;
    Ok(())
}

pub fn sync_destination_key(destination: &str, port: Option<u16>) -> String {
    match port {
        Some(port) => format!("{destination}:{port}"),
        None => destination.to_owned(),
    }
}

pub fn sent_sync_marker(data: &Path, destination: &str) -> Option<DateTime<Utc>> {
    load_sync_state(data).sent.get(destination).copied()
}

pub fn received_sync_marker(data: &Path, destination: &str) -> Option<DateTime<Utc>> {
    load_sync_state(data).received.get(destination).copied()
}

pub fn update_sent_sync_marker(
    data: &Path,
    destination: &str,
    marker: DateTime<Utc>,
) -> Result<(), String> {
    let mut state = load_sync_state(data);
    state.sent.insert(destination.to_owned(), marker);
    save_sync_state(data, &state)
}

pub fn update_received_sync_marker(
    data: &Path,
    destination: &str,
    marker: DateTime<Utc>,
) -> Result<(), String> {
    let mut state = load_sync_state(data);
    state.received.insert(destination.to_owned(), marker);
    save_sync_state(data, &state)
}

pub fn export_history_since(
    data: &Path,
    output: &Path,
    force: bool,
    since: Option<DateTime<Utc>>,
) -> Result<usize, String> {
    let file = if force {
        std::fs::File::create(output)
    } else {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(output)
    }
    .map_err(|error| format!("could not create {}: {error}", output.display()))?;
    let mut writer = std::io::BufWriter::new(file);
    let (count, _) = export_history_writer_since(data, &mut writer, since)?;
    writer
        .get_ref()
        .sync_all()
        .map_err(|error| error.to_string())?;
    Ok(count)
}

pub fn export_history(data: &Path, output: &Path, force: bool) -> Result<usize, String> {
    export_history_since(data, output, force, None)
}

fn for_each_imported_entry(
    reader: impl BufRead,
    mut visit: impl FnMut(ClipboardEntry),
) -> Result<usize, String> {
    let mut imported = 0usize;
    for line in reader.lines() {
        let line = line.map_err(|error| error.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(entry) = serde_json::from_str::<ClipboardEntry>(&line) {
            imported += 1;
            visit(entry);
        }
    }
    Ok(imported)
}

fn merge_imported_entries(
    data: &Path,
    reader: impl BufRead,
    replace: bool,
) -> Result<(usize, usize, Option<DateTime<Utc>>), String> {
    let existing = load_history(&history_path(data));
    let mut by_id = std::collections::BTreeMap::new();
    for entry in existing {
        by_id.insert(entry.id.clone(), entry);
    }
    let before = by_id.len();
    let mut newest_imported = None;
    let ingested_at = Utc::now();
    let total_before = for_each_imported_entry(reader, |mut entry| {
        let source_synced_at = entry.ingested_at.unwrap_or(entry.created_at);
        newest_imported = Some(
            newest_imported.map_or(source_synced_at, |newest: DateTime<Utc>| {
                newest.max(source_synced_at)
            }),
        );
        let unchanged = by_id.get(&entry.id).is_some_and(|existing| {
            existing.created_at == entry.created_at
                && existing.text == entry.text
                && existing.mime == entry.mime
                && existing.data == entry.data
        });
        if unchanged {
            entry.ingested_at = by_id[&entry.id].ingested_at;
        } else {
            entry.ingested_at = Some(ingested_at);
        }
        if replace {
            by_id.insert(entry.id.clone(), entry);
        } else {
            by_id.entry(entry.id.clone()).or_insert(entry);
        }
    })?;
    let mut entries: Vec<_> = by_id.into_values().collect();
    entries.sort_by_key(|entry| entry.created_at);
    let mut total_bytes: usize = entries.iter().map(entry_size).sum();
    let mut remove = 0usize;
    while entries.len() - remove > HISTORY_LIMIT || total_bytes > MAX_HISTORY_BYTES {
        total_bytes = total_bytes.saturating_sub(entry_size(&entries[remove]));
        remove += 1;
    }
    if remove > 0 {
        entries.drain(..remove);
    }
    let added = entries.len().saturating_sub(before);
    replace_history(data, &entries)?;
    Ok((added, total_before.saturating_sub(added), newest_imported))
}

pub fn import_counts_reader(data: &Path, reader: impl BufRead) -> Result<(usize, usize), String> {
    let existing = load_history(&history_path(data));
    let existing_ids: std::collections::BTreeSet<_> =
        existing.iter().map(|entry| entry.id.as_str()).collect();
    let mut added = 0usize;
    let imported = for_each_imported_entry(reader, |entry| {
        if !existing_ids.contains(entry.id.as_str()) {
            added += 1;
        }
    })?;
    Ok((added, imported.saturating_sub(added)))
}

pub fn import_counts(data: &Path, input: &Path) -> Result<(usize, usize), String> {
    if !input.is_file() {
        return Err(format!("{} is not a clipboard export", input.display()));
    }
    let file = std::fs::File::open(input).map_err(|error| error.to_string())?;
    import_counts_reader(data, BufReader::new(file))
}

pub fn import_history_reader(
    data: &Path,
    reader: impl BufRead,
    replace: bool,
) -> Result<(usize, usize), String> {
    merge_imported_entries(data, reader, replace).map(|(added, skipped, _)| (added, skipped))
}

pub fn import_history_reader_with_watermark(
    data: &Path,
    reader: impl BufRead,
    replace: bool,
) -> Result<(usize, usize, Option<DateTime<Utc>>), String> {
    merge_imported_entries(data, reader, replace)
}

pub fn import_history(data: &Path, input: &Path, replace: bool) -> Result<(usize, usize), String> {
    if !input.is_file() {
        return Err(format!("{} is not a clipboard export", input.display()));
    }
    let file = std::fs::File::open(input).map_err(|error| error.to_string())?;
    import_history_reader(data, BufReader::new(file), replace)
}

pub fn import_history_text(
    data: &Path,
    text: &str,
    replace: bool,
) -> Result<(usize, usize), String> {
    import_history_reader(data, text.as_bytes(), replace)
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
    let needle = search.to_lowercase();
    let mut entries = load_history(&history_path(data));
    let Some(index) = entries
        .iter()
        .rposition(|entry| entry.text.to_lowercase().contains(&needle))
    else {
        return Ok(None);
    };
    let entry = entries.remove(index);
    replace_history(data, &entries)?;
    Ok(Some(entry))
}

pub fn clear_history_would_remove(data: &Path, keep: usize) -> usize {
    let entries = load_history(&history_path(data));
    entries.len().saturating_sub(keep.min(entries.len()))
}

pub fn clear_history_before_would_remove(data: &Path, cutoff: DateTime<Utc>, keep: usize) -> usize {
    let entries = load_history(&history_path(data));
    let mut retained: Vec<_> = entries
        .iter()
        .filter(|entry| entry.created_at >= cutoff)
        .collect();
    let keep = keep.min(retained.len());
    if retained.len() > keep {
        retained.drain(..retained.len() - keep);
    }
    entries.len() - retained.len()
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
    let exclusions = exclusions
        .iter()
        .map(|exclusion| exclusion.to_lowercase())
        .collect::<Vec<_>>();
    clipboard_text_excluded_lowercase(text, &exclusions)
}

fn clipboard_text_excluded_lowercase(text: &str, exclusions: &[String]) -> bool {
    if exclusions.is_empty() {
        return false;
    }
    let text = text.to_lowercase();
    exclusions.iter().any(|exclusion| text.contains(exclusion))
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
    Ok(chrono::Duration::seconds(seconds))
}

pub fn clear_history_before(
    data: &Path,
    cutoff: DateTime<Utc>,
    keep: usize,
) -> Result<usize, String> {
    let mut entries = load_history(&history_path(data));
    let before = entries.len();
    entries.retain(|entry| entry.created_at >= cutoff);
    let keep = keep.min(entries.len());
    if entries.len() > keep {
        entries.drain(..entries.len() - keep);
    }
    let removed = before - entries.len();
    replace_history(data, &entries)?;
    Ok(removed)
}

fn image_fingerprint(width: u32, height: u32, bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in width
        .to_le_bytes()
        .into_iter()
        .chain(height.to_le_bytes())
        .chain(bytes.iter().copied())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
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
    let mut last_image = None;
    let exclusions = exclusions
        .iter()
        .map(|exclusion| exclusion.to_lowercase())
        .collect::<Vec<_>>();
    loop {
        match clipboard.get_text() {
            Ok(text) => {
                last_image = None;
                if clipboard_text_excluded_lowercase(&text, &exclusions) {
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
            Err(arboard::Error::ContentNotAvailable) => match clipboard.get_image() {
                Ok(image) => {
                    last_excluded = None;
                    let width = u32::try_from(image.width).map_err(|error| error.to_string())?;
                    let height = u32::try_from(image.height).map_err(|error| error.to_string())?;
                    let fingerprint = image_fingerprint(width, height, &image.bytes);
                    if last_image != Some(fingerprint) {
                        last_image = Some(fingerprint);
                        let mut png = Vec::new();
                        PngEncoder::new(&mut png)
                            .write_image(&image.bytes, width, height, ColorType::Rgba8.into())
                            .map_err(|error| error.to_string())?;
                        if let Some(entry) = record_image(data, &png, "image/png")? {
                            report.recorded += 1;
                            recorded(&entry);
                        }
                    }
                }
                Err(arboard::Error::ContentNotAvailable) => {}
                Err(error) => return Err(error.to_string()),
            },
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

#[cfg(unix)]
fn clipboard_control_socket(
    destination: &str,
    port: Option<u16>,
    identity: Option<&Path>,
) -> Option<PathBuf> {
    use sha2::{Digest as _, Sha256};
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let uid = rustix::process::geteuid().as_raw();
    let directory = std::env::temp_dir().join(format!("hl-ssh-{uid}"));
    std::fs::create_dir_all(&directory).ok()?;
    let metadata = std::fs::metadata(&directory).ok()?;
    if metadata.uid() != uid {
        return None;
    }
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).ok()?;
    static INVOCATION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let invocation = INVOCATION.get_or_init(|| uuid::Uuid::new_v4().simple().to_string());
    let mut hasher = Sha256::new();
    for field in [
        invocation.as_str(),
        destination,
        &port.map_or_else(String::new, |port| port.to_string()),
        &identity.map_or_else(String::new, |path| path.to_string_lossy().into_owned()),
    ] {
        hasher.update(field.len().to_be_bytes());
        hasher.update(field.as_bytes());
    }
    let digest = hasher.finalize();
    let mut hash = String::with_capacity(32);
    for byte in &digest[..16] {
        hash.push_str(&format!("{byte:02x}"));
    }
    Some(directory.join(format!("clipboard-{hash}")))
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
    #[cfg(unix)]
    if let Some(socket) = clipboard_control_socket(destination, port, identity) {
        command
            .arg("-o")
            .arg("ControlMaster=auto")
            .arg("-o")
            .arg("ControlPersist=60")
            .arg("-o")
            .arg(format!("ControlPath={}", socket.display()));
    }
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

pub fn send_history_ssh(
    destination: &str,
    port: Option<u16>,
    identity: Option<&Path>,
    data: &Path,
    since: Option<DateTime<Utc>>,
) -> Result<(usize, Option<DateTime<Utc>>), String> {
    let mut command = ssh_clipboard_command(
        destination,
        port,
        identity,
        &remote_hyperlattice_command("clipboard import - --replace"),
    )?;
    command.stdin(Stdio::piped());
    let mut child = command.spawn().map_err(|error| error.to_string())?;
    let write_result = {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "could not open ssh input".to_owned())?;
        export_history_writer_since(data, &mut stdin, since)
    };
    let output = child
        .wait_with_output()
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        let sent =
            write_result.map_err(|error| format!("could not stream clipboard history: {error}"))?;
        Ok(sent)
    } else {
        Err(format!(
            "remote clipboard import failed: {}",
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

pub fn receive_history_ssh(
    destination: &str,
    port: Option<u16>,
    identity: Option<&Path>,
    data: &Path,
    since: Option<DateTime<Utc>>,
) -> Result<(usize, usize, Option<DateTime<Utc>>), String> {
    let export = if let Some(since) = since {
        format!("clipboard export - --since {}", since.to_rfc3339())
    } else {
        "clipboard export -".to_owned()
    };
    let mut command = ssh_clipboard_command(
        destination,
        port,
        identity,
        &remote_hyperlattice_command(&export),
    )?;
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut spool = tempfile::NamedTempFile::new().map_err(|error| error.to_string())?;
    let mut child = command.spawn().map_err(|error| error.to_string())?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "could not open ssh output".to_owned())?;
    let mut stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| "could not open ssh error output".to_owned())?;
    let stderr_reader = std::thread::spawn(move || {
        let mut stderr = Vec::new();
        let result = stderr_pipe.read_to_end(&mut stderr).map(|_| stderr);
        (result, stderr_pipe)
    });
    let copy_result = std::io::copy(&mut stdout, &mut spool);
    if let Err(error) = copy_result {
        drop(stdout);
        let _ = child.kill();
        let _ = child.wait();
        let _ = stderr_reader.join();
        return Err(format!("could not spool clipboard export: {error}"));
    }
    let status = child.wait().map_err(|error| error.to_string())?;
    let (stderr_result, _) = stderr_reader
        .join()
        .map_err(|_| "could not read ssh error output".to_owned())?;
    let stderr = stderr_result.map_err(|error| error.to_string())?;
    if !status.success() {
        return Err(format!(
            "remote clipboard export failed: {}",
            String::from_utf8_lossy(&stderr).trim()
        ));
    }
    spool.rewind().map_err(|error| error.to_string())?;
    import_history_reader_with_watermark(data, BufReader::new(spool), true)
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
                data,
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
                ingested_at: None,
                text: "old".into(),
                mime: None,
                data: None,
            },
            ClipboardEntry {
                id: "middle".into(),
                created_at: now - chrono::Duration::days(2),
                ingested_at: None,
                text: "middle".into(),
                mime: None,
                data: None,
            },
            ClipboardEntry {
                id: "new".into(),
                created_at: now,
                ingested_at: None,
                text: "new".into(),
                mime: None,
                data: None,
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
                ingested_at: None,
                text: "old".into(),
                mime: None,
                data: None,
            },
            ClipboardEntry {
                id: "new".into(),
                created_at: now,
                ingested_at: None,
                text: "new".into(),
                mime: None,
                data: None,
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
    fn incremental_export_uses_import_ingestion_time() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let imported =
            "{\"id\":\"old-copy\",\"created_at\":\"2020-01-01T00:00:00Z\",\"text\":\"copied\"}\n";
        let (added, _, watermark) =
            import_history_reader_with_watermark(data, imported.as_bytes(), true).unwrap();
        assert_eq!(added, 1);
        assert_eq!(
            watermark,
            Some(
                DateTime::parse_from_rfc3339("2020-01-01T00:00:00Z")
                    .unwrap()
                    .with_timezone(&Utc)
            )
        );
        let cutoff = DateTime::parse_from_rfc3339("2020-01-01T00:00:01Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut exported = Vec::new();
        let (count, _) = export_history_writer_since(data, &mut exported, Some(cutoff)).unwrap();
        assert_eq!(count, 1);
        let entry: serde_json::Value = serde_json::from_slice(&exported).unwrap();
        assert_eq!(entry["id"], "old-copy");
        assert!(entry["ingested_at"].is_string());
        let entries = load_history(&history_path(data));
        assert_eq!(
            entries[0].created_at.to_rfc3339(),
            "2020-01-01T00:00:00+00:00"
        );
        assert!(entries[0].ingested_at.unwrap() > cutoff);
    }

    #[test]
    fn import_watermark_preserves_the_source_ingestion_time() {
        let dir = tempfile::tempdir().unwrap();
        let imported = concat!(
            "{\"id\":\"remote-copy\",\"created_at\":\"2020-01-01T00:00:00Z\",",
            "\"ingested_at\":\"2026-01-02T03:04:05Z\",\"text\":\"copied\"}\n"
        );
        let (_, _, watermark) =
            import_history_reader_with_watermark(dir.path(), imported.as_bytes(), true).unwrap();
        assert_eq!(
            watermark,
            Some(
                DateTime::parse_from_rfc3339("2026-01-02T03:04:05Z")
                    .unwrap()
                    .with_timezone(&Utc)
            )
        );
        let entries = load_history(&history_path(dir.path()));
        assert!(entries[0].ingested_at.unwrap().to_rfc3339() != "2026-01-02T03:04:05+00:00");
    }

    #[cfg(unix)]
    #[test]
    fn clipboard_control_sockets_are_scoped_and_private() {
        use std::os::unix::fs::PermissionsExt as _;

        let socket = clipboard_control_socket("office", None, None).unwrap();
        assert_eq!(
            socket,
            clipboard_control_socket("office", None, None).unwrap()
        );
        assert_ne!(socket, clipboard_control_socket("lab", None, None).unwrap());
        assert_ne!(
            socket,
            clipboard_control_socket("office", Some(2222), None).unwrap()
        );
        assert_ne!(
            socket,
            clipboard_control_socket("office", None, Some(Path::new("/tmp/key"))).unwrap()
        );
        assert!(socket.as_os_str().len() < 100);
        let mode = std::fs::metadata(socket.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
        let command = ssh_clipboard_command("office", None, None, "true").unwrap();
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().any(|arg| arg == "ControlMaster=auto"));
        assert!(
            args.iter()
                .any(|arg| arg == &format!("ControlPath={}", socket.display()))
        );
    }

    #[test]
    fn malformed_history_lines_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = history_path(dir.path());
        std::fs::write(&path, "not json\n").unwrap();
        assert!(load_history(&path).is_empty());
    }
}

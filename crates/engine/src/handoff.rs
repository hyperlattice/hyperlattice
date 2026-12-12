use chrono::{DateTime, Utc};
use lz4_flex::frame::FrameDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

use crate::process::git_command;

const CONTAINER_MAGIC: &[u8; 8] = b"HLHOF001";
const ARCHIVE_MAGIC: &[u8; 8] = b"HLUAF001";
const SECTION_BUNDLE: &str = "commits.bundle";
const SECTION_PATCH: &str = "tracked.patch";
const SECTION_UNTRACKED: &str = "untracked.files";
const SECTION_TRANSCRIPT: &str = "transcript.jsonl";
const SECTION_MANIFEST: &str = "manifest.json";
const COMPRESSION_NONE: u8 = 0;
const COMPRESSION_LZ4: u8 = 1;
const COMPRESSION_ZSTD: u8 = 2;
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
const MAX_PATH_BYTES: usize = 4096;
const COPY_BUFFER_BYTES: usize = 64 * 1024;
const MAX_TRANSCRIPT_PACKAGE_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffManifest {
    pub version: u32,
    pub id: String,
    pub created_at: DateTime<Utc>,
    pub workspace: WorkspaceManifest,
    pub session: Option<SessionManifest>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceManifest {
    pub source_root: PathBuf,
    pub head: String,
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub remote_url: Option<String>,
    pub base: Option<String>,
    pub bundle: BundleMode,
    pub include_ignored: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BundleMode {
    None,
    Incremental,
    Full,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionManifest {
    pub title: String,
    pub transcript_bytes: u64,
    #[serde(default)]
    pub provider: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionInfo {
    pub name: String,
    pub compressed: bool,
    #[serde(skip)]
    pub compression: u8,
    pub compressed_len: u64,
    pub uncompressed_len: u64,
    #[serde(skip)]
    pub offset: u64,
}

pub struct CreateOptions<'a> {
    pub full_history: bool,
    pub include_ignored: bool,
    pub transcript: Option<TranscriptInput<'a>>,
}

pub trait TranscriptReader: Read + Seek + Send {}

impl<T: Read + Seek + Send> TranscriptReader for T {}

pub struct TranscriptInput<'a> {
    pub title: String,
    pub provider: Option<String>,
    pub reader: &'a mut dyn TranscriptReader,
}

#[derive(Clone, Debug)]
pub struct CreateSummary {
    pub output: PathBuf,
    pub package_bytes: u64,
    pub manifest: HandoffManifest,
    pub sections: Vec<SectionInfo>,
}

#[derive(Clone, Debug)]
pub struct RestoreOptions {
    pub target: PathBuf,
    pub repository: Option<PathBuf>,
    pub cache_dir: PathBuf,
    pub transcript_dir: PathBuf,
    pub force: bool,
}

#[derive(Clone, Debug)]
pub struct RestoreSummary {
    pub worktree: PathBuf,
    pub repository: PathBuf,
    pub branch: String,
    pub commit: String,
    pub transcript: Option<PathBuf>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Default)]
struct ArchiveStats {
    files: u64,
    symlinks: u64,
    bytes: u64,
    skipped: u64,
    warnings: Vec<String>,
}

impl ArchiveStats {
    fn merge_warning(&mut self, warning: String) {
        if self.warnings.len() < 32 {
            self.warnings.push(warning);
        }
    }
}

fn err(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn command_error(output: &std::process::Output, what: &str) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if stderr.is_empty() {
        format!("{what} exited with {}", output.status)
    } else {
        format!("{what} failed: {stderr}")
    }
}

fn git_output(root: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    git_command()
        .current_dir(root)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("could not run git {}: {error}", args.join(" ")))
}

fn git_stdout(root: &Path, args: &[&str]) -> Option<String> {
    let output = git_output(root, args).ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|text| !text.is_empty())
}

fn git_ok(root: &Path, args: &[&str]) -> bool {
    git_output(root, args).is_ok_and(|output| output.status.success())
}

fn write_u16(file: &mut File, value: u16) -> io::Result<()> {
    file.write_all(&value.to_be_bytes())
}

fn write_u64(file: &mut File, value: u64) -> io::Result<()> {
    file.write_all(&value.to_be_bytes())
}

fn read_exact_u16(file: &mut File) -> io::Result<u16> {
    let mut bytes = [0; 2];
    file.read_exact(&mut bytes)?;
    Ok(u16::from_be_bytes(bytes))
}

fn read_exact_u64(file: &mut File) -> io::Result<u64> {
    let mut bytes = [0; 8];
    file.read_exact(&mut bytes)?;
    Ok(u64::from_be_bytes(bytes))
}

struct CountingWriter<W> {
    inner: W,
    written: u64,
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.written = self.written.saturating_add(written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn write_section(
    file: &mut File,
    name: &str,
    compress: bool,
    write_data: &mut dyn FnMut(&mut dyn Write) -> Result<(), String>,
) -> Result<SectionInfo, String> {
    let name_bytes = name.as_bytes();
    if name_bytes.len() > u16::MAX as usize {
        return Err("handoff section name is too long".into());
    }
    write_u16(file, name_bytes.len() as u16).map_err(err)?;
    file.write_all(&[if compress {
        COMPRESSION_ZSTD
    } else {
        COMPRESSION_NONE
    }])
    .map_err(err)?;
    file.write_all(&[0]).map_err(err)?;
    let length_position = file.stream_position().map_err(err)?;
    write_u64(file, 0).map_err(err)?;
    write_u64(file, 0).map_err(err)?;
    file.write_all(name_bytes).map_err(err)?;
    let offset = file.stream_position().map_err(err)?;

    let mut compressed_counting = CountingWriter {
        inner: &mut *file,
        written: 0,
    };
    let uncompressed_len = if compress {
        let encoder =
            zstd::stream::write::Encoder::new(&mut compressed_counting, 1).map_err(err)?;
        let mut uncompressed_counting = CountingWriter {
            inner: encoder,
            written: 0,
        };
        write_data(&mut uncompressed_counting)?;
        let written = uncompressed_counting.written;
        uncompressed_counting.inner.finish().map_err(err)?;
        written
    } else {
        let mut uncompressed_counting = CountingWriter {
            inner: &mut compressed_counting,
            written: 0,
        };
        write_data(&mut uncompressed_counting)?;
        uncompressed_counting.written
    };
    let compressed_len = compressed_counting.written;
    let end = compressed_counting.inner.stream_position().map_err(err)?;
    let file = compressed_counting.inner;

    file.seek(SeekFrom::Start(length_position)).map_err(err)?;
    write_u64(file, uncompressed_len).map_err(err)?;
    write_u64(file, compressed_len).map_err(err)?;
    file.seek(SeekFrom::Start(end)).map_err(err)?;
    Ok(SectionInfo {
        name: name.to_owned(),
        compressed: compress,
        compression: if compress {
            COMPRESSION_ZSTD
        } else {
            COMPRESSION_NONE
        },
        compressed_len,
        uncompressed_len,
        offset,
    })
}

fn write_section_file(
    path: &Path,
    name: &str,
    compress: bool,
    write_data: &mut dyn FnMut(&mut dyn Write) -> Result<(), String>,
) -> Result<SectionInfo, String> {
    let mut file = File::create(path).map_err(err)?;
    write_section(&mut file, name, compress, write_data)
}

fn scan_sections(file: &mut File) -> Result<Vec<SectionInfo>, String> {
    file.seek(SeekFrom::Start(0)).map_err(err)?;
    let mut magic = [0; 8];
    file.read_exact(&mut magic).map_err(err)?;
    if &magic != CONTAINER_MAGIC {
        return Err("not a Hyperlattice handoff package".into());
    }
    let len = file.metadata().map_err(err)?.len();
    let mut sections = Vec::new();
    loop {
        let name_len = match read_exact_u16(file) {
            Ok(value) => value as usize,
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                return Err("handoff package is truncated before its section index".into());
            }
            Err(error) => return Err(err(error)),
        };
        if name_len == 0 {
            break;
        }
        if name_len > 1024 {
            return Err("handoff package contains an invalid section name".into());
        }
        let mut compression = [0; 2];
        file.read_exact(&mut compression).map_err(err)?;
        if compression[1] != 0 {
            return Err("handoff package uses unsupported section flags".into());
        }
        let uncompressed_len = read_exact_u64(file).map_err(err)?;
        let compressed_len = read_exact_u64(file).map_err(err)?;
        let mut name = vec![0; name_len];
        file.read_exact(&mut name).map_err(err)?;
        let name = String::from_utf8(name)
            .map_err(|_| "handoff package contains a non-UTF-8 section name".to_owned())?;
        let offset = file.stream_position().map_err(err)?;
        let end = offset
            .checked_add(compressed_len)
            .ok_or_else(|| "handoff package section length overflow".to_owned())?;
        if end > len {
            return Err(format!("handoff section {name} is truncated"));
        }
        let compressed = match compression[0] {
            COMPRESSION_NONE => false,
            COMPRESSION_LZ4 | COMPRESSION_ZSTD => true,
            other => return Err(format!("unsupported handoff compression type {other}")),
        };
        sections.push(SectionInfo {
            name,
            compressed,
            compression: compression[0],
            compressed_len,
            uncompressed_len,
            offset,
        });
        file.seek(SeekFrom::Start(end)).map_err(err)?;
    }
    Ok(sections)
}

fn section_info(sections: &[SectionInfo], name: &str) -> Option<SectionInfo> {
    sections
        .iter()
        .find(|section| section.name == name)
        .cloned()
}

fn open_section(input: &Path, section: &SectionInfo) -> Result<Box<dyn Read>, String> {
    let mut file = File::open(input).map_err(err)?;
    file.seek(SeekFrom::Start(section.offset)).map_err(err)?;
    let take = file.take(section.compressed_len);
    Ok(match section.compression {
        COMPRESSION_LZ4 => Box::new(FrameDecoder::new(take)),
        COMPRESSION_ZSTD => Box::new(
            zstd::stream::read::Decoder::new(take)
                .map_err(|error| format!("invalid zstd handoff section: {error}"))?,
        ),
        _ => Box::new(take),
    })
}

fn copy_section(
    input: &Path,
    section: &SectionInfo,
    output: &mut dyn Write,
    limit: Option<u64>,
) -> Result<u64, String> {
    let mut reader = open_section(input, section)?;
    let copied = if let Some(limit) = limit {
        io::copy(&mut reader.by_ref().take(limit.saturating_add(1)), output).map_err(err)?
    } else {
        io::copy(&mut reader, output).map_err(err)?
    };
    if copied != section.uncompressed_len {
        return Err(format!(
            "handoff section {} decoded to {copied} bytes, expected {}",
            section.name, section.uncompressed_len
        ));
    }
    if limit.is_some_and(|limit| copied > limit) {
        return Err(format!(
            "handoff section {} exceeds its size limit",
            section.name
        ));
    }
    Ok(copied)
}

fn extract_section(input: &Path, section: &SectionInfo, output: &Path) -> Result<(), String> {
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent).map_err(err)?;
    }
    let mut file = File::create(output).map_err(err)?;
    copy_section(input, section, &mut file, None)?;
    file.flush().map_err(err)?;
    Ok(())
}

fn read_manifest(input: &Path, sections: &[SectionInfo]) -> Result<HandoffManifest, String> {
    let section = section_info(sections, SECTION_MANIFEST)
        .ok_or_else(|| "handoff package is missing its manifest".to_owned())?;
    if section.uncompressed_len > MAX_MANIFEST_BYTES {
        return Err("handoff manifest exceeds the size limit".into());
    }
    let mut bytes = Vec::new();
    copy_section(input, &section, &mut bytes, Some(MAX_MANIFEST_BYTES))?;
    let manifest: HandoffManifest = serde_json::from_slice(&bytes)
        .map_err(|error| format!("invalid handoff manifest: {error}"))?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

fn valid_commit_id(commit: &str) -> bool {
    matches!(commit.len(), 40 | 64) && commit.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn validate_manifest(manifest: &HandoffManifest) -> Result<(), String> {
    if manifest.version != 1 {
        return Err(format!(
            "unsupported handoff format version {}",
            manifest.version
        ));
    }
    if manifest.id.is_empty()
        || manifest.id.len() > 128
        || !manifest
            .id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err("handoff manifest contains an unsafe session id".into());
    }
    if !valid_commit_id(&manifest.workspace.head) {
        return Err("handoff manifest contains an invalid HEAD commit".into());
    }
    if let Some(base) = manifest.workspace.base.as_deref()
        && !valid_commit_id(base)
    {
        return Err("handoff manifest contains an invalid base commit".into());
    }
    if manifest
        .workspace
        .remote_url
        .as_deref()
        .is_some_and(|remote| remote.starts_with('-'))
    {
        return Err("handoff manifest contains an unsafe remote URL".into());
    }
    Ok(())
}

pub fn inspect(input: &Path) -> Result<(HandoffManifest, Vec<SectionInfo>), String> {
    let mut file = File::open(input).map_err(err)?;
    let sections = scan_sections(&mut file)?;
    let manifest = read_manifest(input, &sections)?;
    Ok((manifest, sections))
}

fn portable_relative_path(text: &str) -> Option<PathBuf> {
    if text.is_empty() || text.len() > MAX_PATH_BYTES || text.contains('\\') {
        return None;
    }
    let path = Path::new(text);
    if path.is_absolute() {
        return None;
    }
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!clean.as_os_str().is_empty()).then_some(clean)
}

fn lexical_join_inside(root: &Path, start: &Path, link: &Path) -> Option<PathBuf> {
    let mut out = start.to_path_buf();
    for component in link.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    out.strip_prefix(root).ok()?;
    Some(out)
}

fn write_archive_entry_path(writer: &mut dyn Write, text: &str) -> io::Result<()> {
    writer.write_all(&(text.len() as u32).to_be_bytes())?;
    writer.write_all(text.as_bytes())
}

fn write_untracked_archive(
    root: &Path,
    include_ignored: bool,
    excluded_output: Option<&Path>,
    writer: &mut dyn Write,
) -> Result<ArchiveStats, String> {
    writer.write_all(ARCHIVE_MAGIC).map_err(err)?;
    let mut command = git_command();
    command
        .current_dir(root)
        .arg("ls-files")
        .arg("-z")
        .arg("--others");
    if !include_ignored {
        command.arg("--exclude-standard");
    }
    command.stdin(Stdio::null()).stderr(Stdio::null());
    let mut child = command
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not list untracked files: {error}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "could not read untracked file list".to_owned())?;
    let mut paths = BufReader::new(stdout);
    let mut stats = ArchiveStats::default();
    loop {
        let mut bytes = Vec::new();
        let read = paths.read_until(0, &mut bytes).map_err(err)?;
        if read == 0 {
            break;
        }
        bytes.pop();
        let Ok(text) = std::str::from_utf8(&bytes) else {
            stats.skipped += 1;
            stats.merge_warning("skipped an untracked path that is not valid UTF-8".into());
            continue;
        };
        let Some(relative) = portable_relative_path(text) else {
            stats.skipped += 1;
            stats.merge_warning(format!("skipped unsafe untracked path {text}"));
            continue;
        };
        if excluded_output == Some(relative.as_path()) {
            continue;
        }
        let source = root.join(&relative);
        let Ok(metadata) = std::fs::symlink_metadata(&source) else {
            continue;
        };
        let file_type = metadata.file_type();
        if file_type.is_symlink() {
            let Ok(target) = std::fs::read_link(&source) else {
                stats.skipped += 1;
                continue;
            };
            let Some(target_text) = target.to_str() else {
                stats.skipped += 1;
                stats.merge_warning(format!("skipped non-UTF-8 symlink target at {text}"));
                continue;
            };
            if target.is_absolute()
                || lexical_join_inside(root, source.parent().unwrap_or(root), &target).is_none()
            {
                stats.skipped += 1;
                stats.merge_warning(format!("skipped symlink escaping the workspace at {text}"));
                continue;
            }
            writer.write_all(&[2]).map_err(err)?;
            write_archive_entry_path(writer, text).map_err(err)?;
            writer.write_all(&0o777u64.to_be_bytes()).map_err(err)?;
            writer
                .write_all(&(target_text.len() as u64).to_be_bytes())
                .map_err(err)?;
            writer.write_all(target_text.as_bytes()).map_err(err)?;
            stats.symlinks += 1;
            continue;
        }
        if !file_type.is_file() {
            stats.skipped += 1;
            stats.merge_warning(format!("skipped unsupported untracked file type at {text}"));
            continue;
        }
        let mut input = File::open(&source).map_err(err)?;
        writer.write_all(&[1]).map_err(err)?;
        write_archive_entry_path(writer, text).map_err(err)?;
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt as _;
            u64::from(metadata.permissions().mode() & 0o777)
        };
        #[cfg(not(unix))]
        let mode = 0o644u64;
        writer.write_all(&mode.to_be_bytes()).map_err(err)?;
        writer
            .write_all(&metadata.len().to_be_bytes())
            .map_err(err)?;
        let copied = copy_limited(&mut input, writer, metadata.len()).map_err(err)?;
        if copied != metadata.len() {
            return Err(format!("untracked file changed while reading: {text}"));
        }
        stats.files += 1;
        stats.bytes = stats.bytes.saturating_add(metadata.len());
    }
    writer.write_all(&[0]).map_err(err)?;
    let status = child.wait().map_err(err)?;
    if !status.success() {
        return Err(format!("git ls-files exited with {status}"));
    }
    Ok(stats)
}

fn copy_limited(reader: &mut dyn Read, writer: &mut dyn Write, len: u64) -> io::Result<u64> {
    let mut remaining = len;
    let mut total = 0u64;
    let mut buffer = vec![0; COPY_BUFFER_BYTES];
    while remaining > 0 {
        let wanted = remaining.min(buffer.len() as u64) as usize;
        let read = reader.read(&mut buffer[..wanted])?;
        if read == 0 {
            break;
        }
        writer.write_all(&buffer[..read])?;
        remaining -= read as u64;
        total += read as u64;
    }
    Ok(total)
}

fn path_has_symlink_component(root: &Path, relative: &Path, include_self: bool) -> bool {
    let mut current = root.to_path_buf();
    let components: Vec<_> = relative.components().collect();
    let last = components
        .len()
        .saturating_sub(if include_self { 1 } else { 0 });
    for component in components.into_iter().take(last) {
        current.push(component.as_os_str());
        if std::fs::symlink_metadata(&current)
            .map(|metadata| metadata.file_type().is_symlink())
            .unwrap_or(false)
        {
            return true;
        }
    }
    false
}

fn restore_untracked_archive(
    reader: &mut dyn Read,
    root: &Path,
    overwrite: bool,
    #[allow(unused_variables, clippy::ptr_arg)] warnings: &mut Vec<String>,
) -> Result<(), String> {
    let mut magic = [0; 8];
    reader.read_exact(&mut magic).map_err(err)?;
    if &magic != ARCHIVE_MAGIC {
        return Err("handoff untracked-file archive is invalid".into());
    }
    loop {
        let mut kind = [0; 1];
        reader.read_exact(&mut kind).map_err(err)?;
        if kind[0] == 0 {
            break;
        }
        let mut path_len = [0; 4];
        reader.read_exact(&mut path_len).map_err(err)?;
        let path_len = u32::from_be_bytes(path_len) as usize;
        if path_len == 0 || path_len > MAX_PATH_BYTES {
            return Err("handoff untracked-file archive contains an invalid path".into());
        }
        let mut path = vec![0; path_len];
        reader.read_exact(&mut path).map_err(err)?;
        let mut mode = [0; 8];
        reader.read_exact(&mut mode).map_err(err)?;
        let mode = u64::from_be_bytes(mode);
        let mut len = [0; 8];
        reader.read_exact(&mut len).map_err(err)?;
        let len = u64::from_be_bytes(len);
        let text = std::str::from_utf8(&path)
            .map_err(|_| "handoff archive contains a non-UTF-8 path".to_owned())?;
        let Some(relative) = portable_relative_path(text) else {
            return Err(format!("handoff archive contains unsafe path {text}"));
        };
        let target = root.join(&relative);
        if path_has_symlink_component(root, &relative, false) {
            return Err(format!(
                "handoff archive path crosses a symbolic link: {text}"
            ));
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(err)?;
        }
        if target.exists() || target.symlink_metadata().is_ok() {
            if !overwrite {
                return Err(format!(
                    "untracked file already exists in the handoff worktree: {text}"
                ));
            }
            if target.is_dir() && !target.is_symlink() {
                return Err(format!(
                    "refusing to replace an existing directory in the handoff worktree: {text}"
                ));
            }
            std::fs::remove_file(&target).map_err(err)?;
        }
        match kind[0] {
            1 => {
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&target)
                    .map_err(err)?;
                let copied = copy_limited(reader, &mut file, len).map_err(err)?;
                if copied != len {
                    return Err(format!("handoff archive is truncated at {text}"));
                }
                file.flush().map_err(err)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    std::fs::set_permissions(
                        &target,
                        std::fs::Permissions::from_mode((mode & 0o777) as u32),
                    )
                    .map_err(err)?;
                }
            }
            2 => {
                if len > MAX_PATH_BYTES as u64 {
                    return Err(format!("handoff symlink target at {text} is too long"));
                }
                let mut target_bytes = Vec::new();
                let copied = copy_limited(reader, &mut target_bytes, len).map_err(err)?;
                if copied != len {
                    return Err(format!("handoff archive is truncated at symlink {text}"));
                }
                let link_target = String::from_utf8(target_bytes)
                    .map_err(|_| format!("handoff symlink target at {text} is not UTF-8"))?;
                let link_target_path = Path::new(&link_target);
                if link_target_path.is_absolute()
                    || lexical_join_inside(root, target.parent().unwrap_or(root), link_target_path)
                        .is_none()
                {
                    return Err(format!(
                        "handoff symlink target escapes the worktree: {text}"
                    ));
                }
                #[cfg(unix)]
                std::os::unix::fs::symlink(&link_target, &target).map_err(err)?;
                #[cfg(not(unix))]
                warnings.push(format!("skipped symlink on this platform: {text}"));
            }
            other => {
                return Err(format!(
                    "handoff archive contains unknown entry type {other}"
                ));
            }
        }
    }
    Ok(())
}

fn normalize_remote_url(root: &Path, url: &str) -> String {
    if let Some(scheme_end) = url.find("://") {
        let authority_start = scheme_end + 3;
        let authority_end = url[authority_start..]
            .find('/')
            .map(|index| authority_start + index)
            .unwrap_or(url.len());
        if let Some(at) = url[authority_start..authority_end].find('@') {
            let userinfo_end = authority_start + at + 1;
            return format!("{}{}", &url[..authority_start], &url[userinfo_end..]);
        }
        return url.to_owned();
    }
    if url.starts_with("git@") || url.split('/').next().is_some_and(|part| part.contains(':')) {
        return url.to_owned();
    }
    let candidate = if Path::new(url).is_absolute() {
        PathBuf::from(url)
    } else {
        root.join(url)
    };
    std::fs::canonicalize(&candidate)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or(url.to_owned())
}

pub fn write_transcript_events<W: Write>(
    mut writer: W,
    title: &str,
    cwd: &Path,
    events: &[hl_core::AgentEvent],
) -> io::Result<()> {
    let header = serde_json::json!({
        "cwd": cwd.to_string_lossy(),
        "title": title,
        "type": "session",
    });
    serde_json::to_writer(&mut writer, &header)?;
    writer.write_all(b"\n")?;
    for event in events {
        let value = match event {
            hl_core::AgentEvent::UserMessage(text) => {
                serde_json::json!({ "role": "user", "text": text })
            }
            hl_core::AgentEvent::TextDelta(text) => {
                serde_json::json!({ "role": "assistant", "text": text })
            }
            hl_core::AgentEvent::ThoughtDelta(text) => {
                serde_json::json!({ "role": "thought", "text": text })
            }
            hl_core::AgentEvent::StatusNote(text) => {
                serde_json::json!({ "role": "note", "text": text })
            }
            hl_core::AgentEvent::ShellOutput {
                command,
                output,
                exit_code,
                local_only,
                verification,
            } => serde_json::json!({
                "command": command,
                "exit_code": exit_code,
                "local_only": local_only,
                "output": output,
                "role": "shell",
                "verification": verification,
            }),
            hl_core::AgentEvent::Compacted {
                summary,
                before_tokens,
                after_tokens,
            } => serde_json::json!({
                "after_tokens": after_tokens,
                "before_tokens": before_tokens,
                "role": "compacted",
                "summary": summary,
            }),
            hl_core::AgentEvent::ReviewResult(review) => {
                serde_json::json!({ "role": "review", "review": review })
            }
            _ => continue,
        };
        serde_json::to_writer(&mut writer, &value)?;
        writer.write_all(b"\n")?;
    }
    writer.flush()
}

fn copy_transcript_bounded(
    reader: &mut dyn TranscriptReader,
    writer: &mut dyn Write,
) -> io::Result<u64> {
    let end = reader.seek(SeekFrom::End(0))?;
    let read_window = (MAX_TRANSCRIPT_PACKAGE_BYTES * 2) as u64;
    if end > read_window {
        reader.seek(SeekFrom::Start(end - read_window))?;
    } else {
        reader.seek(SeekFrom::Start(0))?;
    }
    let mut reader = BufReader::new(reader);
    if end > read_window {
        loop {
            let available = reader.fill_buf()?;
            if available.is_empty() {
                break;
            }
            if let Some(newline) = memchr::memchr(b'\n', available) {
                reader.consume(newline + 1);
                break;
            }
            let len = available.len();
            reader.consume(len);
        }
    }
    let mut tail = Vec::with_capacity(MAX_TRANSCRIPT_PACKAGE_BYTES * 2);
    reader.read_to_end(&mut tail)?;
    let start = if tail.len() > MAX_TRANSCRIPT_PACKAGE_BYTES {
        let oldest_kept = tail.len() - MAX_TRANSCRIPT_PACKAGE_BYTES;
        memchr::memchr(b'\n', &tail[oldest_kept..])
            .map(|index| oldest_kept + index + 1)
            .unwrap_or(tail.len())
    } else {
        0
    };
    writer.write_all(&tail[start..])?;
    Ok((tail.len() - start) as u64)
}

fn write_git_patch(root: &Path, writer: &mut dyn Write) -> Result<(), String> {
    let mut child = git_command()
        .current_dir(root)
        .args([
            "diff",
            "--binary",
            "--full-index",
            "--no-ext-diff",
            "HEAD",
            "--",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not run git diff: {error}"))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "could not read git diff output".to_owned())?;
    io::copy(&mut stdout, writer).map_err(err)?;
    let output = child
        .wait_with_output()
        .map_err(|error| format!("could not finish git diff: {error}"))?;
    if !output.status.success() {
        return Err(command_error(&output, "git diff"));
    }
    Ok(())
}

fn create_git_bundle(
    root: &Path,
    output: &Path,
    full_history: bool,
    base: Option<&str>,
    head: &str,
) -> Result<Option<u64>, String> {
    let mut command = git_command();
    command
        .current_dir(root)
        .arg("bundle")
        .arg("create")
        .arg(output);
    if full_history || base.is_none() {
        command.arg("HEAD");
    } else if base == Some(head) {
        return Ok(None);
    } else {
        command.arg(format!("{}..HEAD", base.unwrap_or_default()));
    }
    let output_command = command
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("could not run git bundle: {error}"))?;
    if !output_command.status.success() {
        return Err(command_error(&output_command, "git bundle"));
    }
    Ok(Some(std::fs::metadata(output).map_err(err)?.len()))
}

#[allow(clippy::too_many_arguments)]
fn write_container(
    output: &Path,
    root: &Path,
    include_ignored: bool,
    full_history: bool,
    base: Option<&str>,
    head: &str,
    mut transcript: Option<TranscriptInput<'_>>,
    mut manifest: HandoffManifest,
) -> Result<CreateSummary, String> {
    let mut file = File::create(output).map_err(err)?;
    file.write_all(CONTAINER_MAGIC).map_err(err)?;
    let mut sections = Vec::new();
    let (bundle_len, transcript_bytes, archive_stats) = std::thread::scope(|scope| {
        let section_temp = tempfile::tempdir().map_err(err)?;
        let bundle_path = section_temp.path().join("commits.bundle");
        let patch_path = section_temp.path().join("tracked.section");
        let untracked_path = section_temp.path().join("untracked.section");
        let transcript_path = section_temp.path().join("transcript.section");
        let bundle_thread_path = bundle_path.clone();
        let bundle = scope
            .spawn(move || create_git_bundle(root, &bundle_thread_path, full_history, base, head));
        let patch_thread_path = patch_path.clone();
        let patch = scope.spawn(move || {
            write_section_file(&patch_thread_path, SECTION_PATCH, true, &mut |writer| {
                write_git_patch(root, writer)
            })
        });
        let excluded_output = std::fs::canonicalize(output)
            .ok()
            .and_then(|path| path.strip_prefix(root).ok().map(Path::to_path_buf));
        let untracked_thread_path = untracked_path.clone();
        let untracked = scope.spawn(move || {
            let mut archive_stats = ArchiveStats::default();
            let section = write_section_file(
                &untracked_thread_path,
                SECTION_UNTRACKED,
                true,
                &mut |writer| {
                    archive_stats = write_untracked_archive(
                        root,
                        include_ignored,
                        excluded_output.as_deref(),
                        writer,
                    )?;
                    Ok(())
                },
            )?;
            Ok::<_, String>((section, archive_stats))
        });
        let transcript_section = transcript.as_mut().map(|input| {
            let transcript_thread_path = transcript_path.clone();
            scope.spawn(move || {
                write_section_file(
                    &transcript_thread_path,
                    SECTION_TRANSCRIPT,
                    true,
                    &mut |writer| {
                        copy_transcript_bounded(input.reader, writer).map_err(err)?;
                        Ok(())
                    },
                )
            })
        });
        let patch_section = patch
            .join()
            .map_err(|_| "git patch worker panicked".to_owned())??;
        let (untracked_section, archive_stats) = untracked
            .join()
            .map_err(|_| "untracked archive worker panicked".to_owned())??;
        let transcript_section = transcript_section
            .map(|handle| {
                handle
                    .join()
                    .map_err(|_| "transcript worker panicked".to_owned())?
            })
            .transpose()?;
        let bundle_len = bundle
            .join()
            .map_err(|_| "git bundle worker panicked".to_owned())??;
        let mut ordered = vec![
            (patch_path, patch_section),
            (untracked_path, untracked_section),
        ];
        let mut transcript_bytes = 0;
        if let Some(section) = transcript_section {
            transcript_bytes = section.uncompressed_len;
            ordered.push((transcript_path, section));
        }
        for (path, section) in ordered {
            let mut input = File::open(&path).map_err(err)?;
            io::copy(&mut input, &mut file).map_err(err)?;
            sections.push(section);
        }
        if bundle_len.is_some() {
            sections.push(write_section(
                &mut file,
                SECTION_BUNDLE,
                false,
                &mut |writer| {
                    let mut input = File::open(&bundle_path).map_err(err)?;
                    io::copy(&mut input, writer).map_err(err)?;
                    Ok(())
                },
            )?);
        }
        Ok::<_, String>((bundle_len, transcript_bytes, archive_stats))
    })?;
    manifest.workspace.bundle = if bundle_len.is_none() {
        BundleMode::None
    } else if full_history || base.is_none() {
        BundleMode::Full
    } else {
        BundleMode::Incremental
    };
    if let Some(session) = manifest.session.as_mut() {
        session.transcript_bytes = transcript_bytes;
    }
    manifest.warnings.extend(archive_stats.warnings.clone());
    let manifest_json = serde_json::to_vec(&manifest)
        .map_err(|error| format!("could not encode handoff manifest: {error}"))?;
    sections.push(write_section(
        &mut file,
        SECTION_MANIFEST,
        false,
        &mut |writer| {
            writer.write_all(&manifest_json).map_err(err)?;
            Ok(())
        },
    )?);
    write_u16(&mut file, 0).map_err(err)?;
    file.flush().map_err(err)?;
    let package_bytes = file.metadata().map_err(err)?.len();
    drop(file);
    Ok(CreateSummary {
        output: output.to_path_buf(),
        package_bytes,
        manifest,
        sections,
    })
}

pub fn create(
    workspace: &Path,
    output: &Path,
    options: CreateOptions<'_>,
) -> Result<CreateSummary, String> {
    let workspace = std::fs::canonicalize(workspace).map_err(err)?;
    let initial = git_stdout(&workspace, &["rev-parse", "--show-toplevel", "HEAD"])
        .ok_or_else(|| format!("{} is not inside a git worktree", workspace.display()))?;
    let mut initial_lines = initial.lines();
    let root_text = initial_lines
        .next()
        .ok_or_else(|| format!("{} is not inside a git worktree", workspace.display()))?;
    let root = std::fs::canonicalize(root_text).map_err(err)?;
    let head = initial_lines
        .next()
        .filter(|head| head.len() >= 40)
        .map(str::to_owned)
        .ok_or_else(|| "cannot hand off a repository without a HEAD commit".to_owned())?;
    let (branch, upstream) = std::thread::scope(|scope| {
        let branch_root = root.clone();
        let branch = scope.spawn(move || {
            git_stdout(
                &branch_root,
                &["symbolic-ref", "--quiet", "--short", "HEAD"],
            )
        });
        let upstream_root = root.clone();
        let upstream = scope.spawn(move || {
            git_stdout(
                &upstream_root,
                &[
                    "rev-parse",
                    "--abbrev-ref",
                    "--symbolic-full-name",
                    "@{upstream}",
                ],
            )
        });
        (
            branch.join().unwrap_or(None),
            upstream.join().unwrap_or(None),
        )
    });
    let (config, base) = std::thread::scope(|scope| {
        let config_root = root.clone();
        let config = scope.spawn(move || git_stdout(&config_root, &["config", "--list"]));
        let base_root = root.clone();
        let upstream = upstream.clone();
        let base = scope.spawn(move || {
            if options.full_history {
                None
            } else {
                upstream
                    .as_deref()
                    .and_then(|upstream| git_stdout(&base_root, &["merge-base", "HEAD", upstream]))
            }
        });
        (config.join().unwrap_or(None), base.join().unwrap_or(None))
    });
    let config_value = |key: &str| {
        config.as_deref().and_then(|config| {
            config
                .lines()
                .filter_map(|line| line.split_once('='))
                .filter(|(candidate, _)| *candidate == key)
                .map(|(_, value)| value.to_owned())
                .next_back()
        })
    };
    let remote_name = branch
        .as_deref()
        .and_then(|branch| config_value(&format!("branch.{branch}.remote")))
        .or_else(|| {
            upstream
                .as_deref()
                .and_then(|upstream| upstream.split('/').next().map(str::to_owned))
        })
        .or_else(|| Some("origin".into()));
    let remote_url = remote_name
        .as_deref()
        .and_then(|remote| config_value(&format!("remote.{remote}.url")))
        .map(|url| normalize_remote_url(&root, &url));
    let parent = output
        .parent()
        .ok_or_else(|| "handoff output path has no parent directory".to_owned())?;
    std::fs::create_dir_all(parent).map_err(err)?;
    let temp = tempfile::tempdir_in(parent).map_err(err)?;
    if output.exists() {
        return Err(format!(
            "handoff output already exists: {}",
            output.display()
        ));
    }
    let temporary_output = temp.path().join("package.hlhandoff");
    let id = uuid::Uuid::new_v4().to_string();
    let transcript_title = options
        .transcript
        .as_ref()
        .map(|transcript| transcript.title.clone());
    let transcript_provider = options
        .transcript
        .as_ref()
        .and_then(|transcript| transcript.provider.clone());
    let manifest = HandoffManifest {
        version: 1,
        id,
        created_at: Utc::now(),
        workspace: WorkspaceManifest {
            source_root: root.clone(),
            head: head.clone(),
            branch,
            upstream,
            remote_url,
            base: base.clone(),
            bundle: BundleMode::None,
            include_ignored: options.include_ignored,
        },
        session: transcript_title.map(|title| SessionManifest {
            title,
            transcript_bytes: 0,
            provider: transcript_provider,
        }),
        warnings: Vec::new(),
    };
    let mut summary = write_container(
        &temporary_output,
        &root,
        options.include_ignored,
        options.full_history,
        base.as_deref(),
        &head,
        options.transcript,
        manifest,
    )?;
    std::fs::rename(&temporary_output, output).map_err(err)?;
    summary.output = output.to_path_buf();
    summary.package_bytes = std::fs::metadata(output).map_err(err)?.len();
    Ok(summary)
}

fn repository_key(manifest: &HandoffManifest) -> String {
    let mut hash = Sha256::new();
    let key = manifest.workspace.remote_url.clone().unwrap_or_else(|| {
        manifest
            .workspace
            .source_root
            .to_string_lossy()
            .into_owned()
    });
    hash.update(key.as_bytes());
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>()[..24]
        .to_owned()
}

fn local_remote_path(remote: &str) -> Option<PathBuf> {
    if remote.contains("://")
        || remote
            .split('/')
            .next()
            .is_some_and(|part| part.contains(':'))
    {
        return None;
    }
    let path = PathBuf::from(remote);
    path.exists().then_some(path)
}

fn clone_local_repository(remote: &Path, repository: &Path) -> Result<(), String> {
    let parent = repository
        .parent()
        .ok_or_else(|| "handoff repository cache path has no parent".to_owned())?;
    std::fs::create_dir_all(parent).map_err(err)?;
    let temporary = parent.join(format!(".clone-{}", uuid::Uuid::new_v4().simple()));
    let output = git_command()
        .args(["clone", "--bare", "--shared", "--quiet"])
        .arg(remote)
        .arg(&temporary)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("could not clone the local handoff remote: {error}"))?;
    if !output.status.success() {
        let _ = std::fs::remove_dir_all(&temporary);
        return Err(command_error(&output, "git clone local handoff remote"));
    }
    if let Err(error) = std::fs::rename(&temporary, repository) {
        let _ = std::fs::remove_dir_all(&temporary);
        if repository.exists() {
            return Ok(());
        }
        return Err(format!(
            "could not install the local handoff repository cache: {error}"
        ));
    }
    Ok(())
}

fn ensure_repository(path: &Path) -> Result<(), String> {
    if !path.exists() {
        std::fs::create_dir_all(path).map_err(err)?;
        let output = git_command()
            .current_dir(path)
            .args(["init", "--quiet"])
            .stdin(Stdio::null())
            .output()
            .map_err(|error| format!("could not initialize handoff repository: {error}"))?;
        if !output.status.success() {
            return Err(command_error(&output, "git init"));
        }
    }
    if !git_ok(path, &["rev-parse", "--git-dir"]) {
        return Err(format!(
            "handoff repository is not a git repository: {}",
            path.display()
        ));
    }
    Ok(())
}

fn commit_exists(repository: &Path, commit: &str) -> bool {
    git_ok(
        repository,
        &["cat-file", "-e", &format!("{commit}^{{commit}}")],
    )
}

fn remote_branch_name(upstream: &str) -> Option<&str> {
    let mut parts = upstream.splitn(2, '/');
    parts.next()?;
    parts.next().filter(|branch| !branch.is_empty())
}

fn fetch_remote_reference(
    repository: &Path,
    remote: &str,
    reference: &str,
    shallow: bool,
) -> Result<std::process::Output, String> {
    let mut command = git_command();
    command
        .current_dir(repository)
        .arg("fetch")
        .arg("--no-tags");
    if shallow {
        command.arg("--depth=1");
    } else {
        command.arg("--unshallow");
    }
    let output = command
        .arg(remote)
        .arg(reference)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("could not fetch handoff prerequisites: {error}"))?;
    if !shallow && !output.status.success() {
        let mut full = git_command();
        full.current_dir(repository)
            .arg("fetch")
            .arg("--no-tags")
            .arg(remote)
            .arg(reference)
            .stdin(Stdio::null());
        return full
            .output()
            .map_err(|error| format!("could not fetch handoff prerequisites: {error}"));
    }
    Ok(output)
}

fn fetch_remote_objects(
    repository: &Path,
    manifest: &HandoffManifest,
    wanted: &str,
) -> Result<(), String> {
    let Some(remote) = manifest.workspace.remote_url.as_deref() else {
        return Err("the handoff does not include a repository remote URL".into());
    };
    let mut refs = Vec::new();
    if let Some(branch) = manifest
        .workspace
        .upstream
        .as_deref()
        .and_then(remote_branch_name)
    {
        refs.push(branch.to_owned());
    }
    if let Some(branch) = manifest.workspace.branch.as_deref() {
        refs.push(branch.to_owned());
    }
    refs.push(manifest.workspace.head.clone());
    refs.dedup();
    let mut errors = Vec::new();
    let mut shallow_refs = Vec::new();
    for reference in &refs {
        let output = fetch_remote_reference(repository, remote, reference, true)?;
        if output.status.success() {
            if commit_exists(repository, wanted) {
                return Ok(());
            }
            shallow_refs.push(reference.clone());
        } else {
            errors.push(String::from_utf8_lossy(&output.stderr).trim().to_owned());
        }
    }
    for reference in shallow_refs.iter().chain(refs.iter()) {
        let output = fetch_remote_reference(repository, remote, reference, false)?;
        if output.status.success() && commit_exists(repository, wanted) {
            return Ok(());
        }
        if !output.status.success() {
            errors.push(String::from_utf8_lossy(&output.stderr).trim().to_owned());
        }
    }
    Err(format!(
        "could not fetch handoff prerequisite objects: {}",
        errors
            .into_iter()
            .filter(|e| !e.is_empty())
            .collect::<Vec<_>>()
            .join("; ")
    ))
}

fn ensure_commit(
    repository: &Path,
    manifest: &HandoffManifest,
    commit: &str,
) -> Result<(), String> {
    if commit_exists(repository, commit) {
        return Ok(());
    }
    fetch_remote_objects(repository, manifest, commit)?;
    if commit_exists(repository, commit) {
        Ok(())
    } else {
        Err(format!(
            "handoff prerequisite commit {commit} is unavailable; recreate the package with --full-history"
        ))
    }
}

fn choose_branch(repository: &Path, manifest: &HandoffManifest) -> String {
    let suffix: String = manifest
        .id
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(8)
        .collect();
    let source = manifest
        .workspace
        .branch
        .as_deref()
        .map(|branch| branch.replace('/', "-"))
        .filter(|branch| branch.len() <= 80)
        .map(|branch| format!("-{branch}"))
        .unwrap_or_default();
    let base = format!("handoff/{suffix}{source}");
    for index in 0..1000 {
        let branch = if index == 0 {
            base.clone()
        } else {
            format!("{base}-{index}")
        };
        if !git_ok(
            repository,
            &["rev-parse", "--verify", &format!("refs/heads/{branch}")],
        ) {
            return branch;
        }
    }
    format!("{base}-{}", uuid::Uuid::new_v4().simple())
}

fn fetch_bundle(repository: &Path, bundle: &Path) -> Result<(), String> {
    let output = git_command()
        .current_dir(repository)
        .arg("fetch")
        .arg("--no-tags")
        .arg(bundle)
        .arg("HEAD")
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("could not fetch the handoff bundle: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(command_error(&output, "git fetch bundle"))
    }
}

fn remove_created_worktree(repository: &Path, target: &Path, branch: &str) {
    let _ = git_command()
        .current_dir(repository)
        .args(["worktree", "remove", "--force"])
        .arg(target)
        .stdin(Stdio::null())
        .output();
    let _ = git_command()
        .current_dir(repository)
        .args(["branch", "-D", branch])
        .stdin(Stdio::null())
        .output();
}

fn apply_patch_section(input: &Path, section: &SectionInfo, target: &Path) -> Result<(), String> {
    let mut reader = open_section(input, section)?;
    let mut child = git_command()
        .current_dir(target)
        .arg("apply")
        .arg("--binary")
        .arg("--whitespace=nowarn")
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not apply the handoff patch: {error}"))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "could not write the handoff patch".to_owned())?;
    io::copy(&mut reader, &mut stdin).map_err(err)?;
    drop(stdin);
    let output = child
        .wait_with_output()
        .map_err(|error| format!("could not finish applying the handoff patch: {error}"))?;
    if !output.status.success() {
        return Err(command_error(&output, "git apply"));
    }
    Ok(())
}

pub fn restore(input: &Path, options: &RestoreOptions) -> Result<RestoreSummary, String> {
    let (manifest, sections) = inspect(input)?;
    let repository = options
        .repository
        .clone()
        .unwrap_or_else(|| options.cache_dir.join(repository_key(&manifest)));
    let needs_remote_base = manifest.workspace.bundle == BundleMode::Incremental
        && manifest
            .workspace
            .base
            .as_deref()
            .is_some_and(|base| !commit_exists(&repository, base));
    if needs_remote_base
        && !repository.exists()
        && let Some(remote) = manifest
            .workspace
            .remote_url
            .as_deref()
            .and_then(local_remote_path)
    {
        clone_local_repository(&remote, &repository)?;
    }
    ensure_repository(&repository)?;
    let temp = tempfile::tempdir().map_err(err)?;
    if !commit_exists(&repository, &manifest.workspace.head) {
        if let Some(base) = manifest.workspace.base.as_deref()
            && manifest.workspace.bundle == BundleMode::Incremental
        {
            ensure_commit(&repository, &manifest, base)?;
        }
        if let Some(section) = section_info(&sections, SECTION_BUNDLE) {
            let bundle = temp.path().join("commits.bundle");
            extract_section(input, &section, &bundle)?;
            fetch_bundle(&repository, &bundle)?;
        }
        ensure_commit(&repository, &manifest, &manifest.workspace.head)?;
    }
    if options.target.exists() {
        let empty = options.target.is_dir()
            && std::fs::read_dir(&options.target)
                .map_err(err)?
                .next()
                .is_none();
        if options.force {
            if options.target.is_dir() {
                std::fs::remove_dir_all(&options.target).map_err(err)?;
            } else {
                std::fs::remove_file(&options.target).map_err(err)?;
            }
        } else if !empty {
            return Err(format!(
                "handoff target is not empty: {}",
                options.target.display()
            ));
        }
    }
    if let Some(parent) = options.target.parent() {
        std::fs::create_dir_all(parent).map_err(err)?;
    }
    let branch = choose_branch(&repository, &manifest);
    crate::worktree::create_at_commit_and_snapshot_cache(
        &repository,
        &branch,
        &options.target,
        &manifest.workspace.head,
    )?;
    let mut warnings = manifest.warnings.clone();
    let transcript_section = section_info(&sections, SECTION_TRANSCRIPT);
    let transcript_output = transcript_section.as_ref().map(|_| {
        options
            .transcript_dir
            .join(format!("{}.jsonl", manifest.id))
    });
    let transcript_staging = temp.path().join("transcript.jsonl");
    let result = std::thread::scope(|scope| {
        let patch_section =
            section_info(&sections, SECTION_PATCH).filter(|section| section.uncompressed_len > 0);
        let patch = patch_section.map(|section| {
            let target = options.target.clone();
            scope.spawn(move || apply_patch_section(input, &section, &target))
        });
        let untracked_section = section_info(&sections, SECTION_UNTRACKED);
        let untracked = untracked_section.map(|section| {
            let target = options.target.clone();
            scope.spawn(move || {
                let mut archive = open_section(input, &section)?;
                let mut warnings = Vec::new();
                restore_untracked_archive(&mut archive, &target, false, &mut warnings)?;
                Ok::<_, String>(warnings)
            })
        });
        let transcript = transcript_section.map(|section| {
            let staging = transcript_staging.clone();
            scope.spawn(move || extract_section(input, &section, &staging))
        });
        let patch_result = patch
            .map(|handle| {
                handle
                    .join()
                    .map_err(|_| "handoff patch worker panicked".to_owned())?
            })
            .transpose();
        let untracked_result = untracked
            .map(|handle| {
                handle
                    .join()
                    .map_err(|_| "untracked restore worker panicked".to_owned())?
            })
            .transpose();
        let transcript_result = transcript
            .map(|handle| {
                handle
                    .join()
                    .map_err(|_| "transcript restore worker panicked".to_owned())?
            })
            .transpose();
        patch_result?;
        transcript_result?;
        warnings.extend(untracked_result?.unwrap_or_default());
        Ok::<_, String>(())
    });
    if let Err(error) = result {
        remove_created_worktree(&repository, &options.target, &branch);
        return Err(error);
    }
    let transcript = if let Some(transcript) = transcript_output {
        std::fs::create_dir_all(&options.transcript_dir).map_err(err)?;
        std::fs::rename(&transcript_staging, &transcript).map_err(err)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&transcript, std::fs::Permissions::from_mode(0o600))
                .map_err(err)?;
        }
        Some(transcript)
    } else {
        None
    };
    Ok(RestoreSummary {
        worktree: options.target.clone(),
        repository,
        branch,
        commit: manifest.workspace.head,
        transcript,
        warnings,
    })
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HandoffInboxRecord {
    pub version: u32,
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub provider: Option<String>,
    pub worktree: PathBuf,
    pub transcript: PathBuf,
    pub received_at: DateTime<Utc>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub deleted: bool,
}

pub fn write_inbox_record(dir: &Path, record: &HandoffInboxRecord) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(err)?;
    let path = dir.join(format!("{}.json", record.id));
    let temporary = dir.join(format!(".{}.json.tmp", record.id));
    let bytes = serde_json::to_vec_pretty(record)
        .map_err(|error| format!("could not encode handoff inbox record: {error}"))?;
    std::fs::write(&temporary, bytes).map_err(err)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600))
            .map_err(err)?;
    }
    std::fs::rename(&temporary, &path).map_err(err)?;
    Ok(path)
}

pub fn read_inbox_records(dir: &Path) -> Vec<HandoffInboxRecord> {
    let mut records: Vec<_> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(std::result::Result::ok)
                .filter_map(|entry| {
                    let path = entry.path();
                    if path.extension().is_none_or(|extension| extension != "json") {
                        return None;
                    }
                    let text = std::fs::read_to_string(path).ok()?;
                    let record: HandoffInboxRecord = serde_json::from_str(&text).ok()?;
                    (record.version == 1 && record.worktree.is_dir() && record.transcript.is_file())
                        .then_some(record)
                })
                .collect()
        })
        .unwrap_or_default();
    records.sort_by_key(|record| record.received_at);
    records
}

pub fn update_inbox_record(
    dir: &Path,
    id: &str,
    archived: Option<bool>,
    deleted: Option<bool>,
) -> Result<(), String> {
    let path = dir.join(format!("{id}.json"));
    let text = std::fs::read_to_string(&path).map_err(err)?;
    let mut record: HandoffInboxRecord = serde_json::from_str(&text)
        .map_err(|error| format!("invalid handoff inbox record: {error}"))?;
    if let Some(value) = archived {
        record.archived = value;
    }
    if let Some(value) = deleted {
        record.deleted = value;
    }
    write_inbox_record(dir, &record)?;
    Ok(())
}

pub fn session_id_for_handoff(id: &str) -> hl_core::SessionId {
    crate::history::session_id("handoff", id)
}

pub fn parse_transcript_events(path: &Path) -> Result<Vec<hl_core::AgentEvent>, String> {
    let file = File::open(path).map_err(err)?;
    parse_transcript_events_reader(file)
}

pub fn parse_transcript_events_reader(
    reader: impl Read,
) -> Result<Vec<hl_core::AgentEvent>, String> {
    let mut events = Vec::new();
    for line in BufReader::new(reader).lines() {
        let line = line.map_err(err)?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        if value.get("type").and_then(|kind| kind.as_str()) == Some("session") {
            continue;
        }
        let role = value.get("role").and_then(|kind| kind.as_str());
        let text = value.get("text").and_then(|kind| kind.as_str());
        match (role, text) {
            (Some("user"), Some(text)) => {
                events.push(hl_core::AgentEvent::UserMessage(text.to_owned()))
            }
            (Some("assistant"), Some(text)) => {
                events.push(hl_core::AgentEvent::TextDelta(text.to_owned()))
            }
            (Some("thought"), Some(text)) => {
                events.push(hl_core::AgentEvent::ThoughtDelta(text.to_owned()))
            }
            (Some("note"), Some(text)) => {
                events.push(hl_core::AgentEvent::StatusNote(text.to_owned()))
            }
            (Some("review"), _) => {
                if let Some(result) = value
                    .get("review")
                    .cloned()
                    .and_then(|review| serde_json::from_value::<hl_core::ReviewResult>(review).ok())
                {
                    events.push(hl_core::AgentEvent::ReviewResult(result));
                }
            }
            (Some("shell"), _) => {
                if let Some(command) = value.get("command").and_then(|item| item.as_str()) {
                    events.push(hl_core::AgentEvent::ShellOutput {
                        command: command.to_owned(),
                        output: value
                            .get("output")
                            .and_then(|item| item.as_str())
                            .unwrap_or("")
                            .to_owned(),
                        exit_code: value
                            .get("exit_code")
                            .and_then(|item| item.as_i64())
                            .map(|code| code as i32),
                        local_only: value
                            .get("local_only")
                            .and_then(|item| item.as_bool())
                            .unwrap_or(false),
                        verification: value
                            .get("verification")
                            .and_then(|item| item.as_bool())
                            .unwrap_or(false),
                    });
                }
            }
            (Some("compacted"), _) => {
                if let Some(summary) = value.get("summary").and_then(|item| item.as_str()) {
                    events.push(hl_core::AgentEvent::Compacted {
                        summary: summary.to_owned(),
                        before_tokens: value.get("before_tokens").and_then(|item| item.as_u64()),
                        after_tokens: value.get("after_tokens").and_then(|item| item.as_u64()),
                    });
                }
            }
            _ => {}
        }
    }
    Ok(events)
}

pub fn transcript_context(path: &Path, max_chars: usize) -> Result<Option<String>, String> {
    const MAX_SEGMENT_CHARS: usize = 4000;
    let file = File::open(path).map_err(err)?;
    let mut segments = std::collections::VecDeque::new();
    let mut total = 0usize;
    for line in BufReader::new(file).lines() {
        let line = line.map_err(err)?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        let role = value.get("role").and_then(|item| item.as_str());
        let label = match role {
            Some("user") => "User",
            Some("assistant") => "Assistant",
            Some("compacted") => "Earlier summary",
            _ => continue,
        };
        let text = if role == Some("compacted") {
            value.get("summary").and_then(|item| item.as_str())
        } else {
            value.get("text").and_then(|item| item.as_str())
        };
        let Some(text) = text.map(str::trim).filter(|text| !text.is_empty()) else {
            continue;
        };
        let mut text: String = text.chars().take(MAX_SEGMENT_CHARS).collect();
        if text.len() < text.trim_end().len() || text.chars().count() == MAX_SEGMENT_CHARS {
            text.push_str(" …");
        }
        let segment = format!("{label}: {text}");
        total += segment.chars().count() + 1;
        segments.push_back(segment);
        while total > max_chars && segments.len() > 1 {
            if let Some(removed) = segments.pop_front() {
                total = total.saturating_sub(removed.chars().count() + 1);
            }
        }
    }
    if segments.is_empty() {
        return Ok(None);
    }
    let mut context = segments.into_iter().collect::<Vec<_>>().join("\n");
    while context.chars().count() > max_chars {
        let remove = context.chars().count() - max_chars;
        context = context.chars().skip(remove + 1).collect();
    }
    Ok(Some(context))
}

pub fn copy_stream(reader: &mut dyn Read, writer: &mut dyn Write) -> io::Result<u64> {
    io::copy(reader, writer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(root: &Path, args: &[&str]) {
        let output = git_command()
            .current_dir(root)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {:?}: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn commit(root: &Path, message: &str) {
        let output = git_command()
            .current_dir(root)
            .args(["commit", "-qm", message])
            .env("GIT_AUTHOR_NAME", "Handoff Test")
            .env("GIT_AUTHOR_EMAIL", "handoff@example.com")
            .env("GIT_COMMITTER_NAME", "Handoff Test")
            .env("GIT_COMMITTER_EMAIL", "handoff@example.com")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn repository(temp: &Path) -> PathBuf {
        let root = temp.join("repo");
        std::fs::create_dir_all(&root).unwrap();
        run(&root, &["init", "-q"]);
        std::fs::write(root.join("tracked.txt"), "one\n").unwrap();
        run(&root, &["add", "tracked.txt"]);
        commit(&root, "initial");
        run(temp, &["clone", "--bare", "-q", "repo", "origin.git"]);
        run(&root, &["remote", "add", "origin", "../origin.git"]);
        let branch = git_stdout(&root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
            .unwrap_or_else(|| "main".into());
        run(&root, &["push", "-q", "-u", "origin", &branch]);
        root
    }

    #[test]
    fn handoff_restores_committed_dirty_and_untracked_state() {
        let temp = tempfile::tempdir().unwrap();
        let root = repository(temp.path());
        std::fs::write(root.join("tracked.txt"), "one\nchanged\n").unwrap();
        std::fs::create_dir_all(root.join("nested")).unwrap();
        std::fs::write(root.join("nested/new.txt"), "untracked\n").unwrap();
        let package = temp.path().join("session.hlhandoff");
        let mut transcript = io::Cursor::new("title\ntranscript\n".as_bytes());
        let summary = create(
            &root,
            &package,
            CreateOptions {
                full_history: true,
                include_ignored: false,
                transcript: Some(TranscriptInput {
                    title: "demo".into(),
                    provider: None,
                    reader: &mut transcript,
                }),
            },
        )
        .unwrap();
        assert!(summary.package_bytes > 0);
        let target = temp.path().join("restored");
        let restored = restore(
            &package,
            &RestoreOptions {
                target: target.clone(),
                repository: None,
                cache_dir: temp.path().join("cache"),
                transcript_dir: temp.path().join("transcripts"),
                force: false,
            },
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(target.join("tracked.txt")).unwrap(),
            "one\nchanged\n"
        );
        assert_eq!(
            std::fs::read_to_string(target.join("nested/new.txt")).unwrap(),
            "untracked\n"
        );
        let mut text = String::new();
        File::open(restored.transcript.unwrap())
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "title\ntranscript\n");
    }

    fn package_with_manifest(manifest: serde_json::Value, temp: &Path) -> PathBuf {
        let package = temp.join("hostile.hlhandoff");
        let mut file = File::create(&package).unwrap();
        file.write_all(CONTAINER_MAGIC).unwrap();
        let bytes = serde_json::to_vec(&manifest).unwrap();
        write_section(&mut file, SECTION_MANIFEST, false, &mut |writer| {
            writer.write_all(&bytes).map_err(err)?;
            Ok(())
        })
        .unwrap();
        write_u16(&mut file, 0).unwrap();
        package
    }

    fn hostile_manifest(id: &str, head: &str) -> serde_json::Value {
        serde_json::json!({
            "version": 1,
            "id": id,
            "created_at": Utc::now(),
            "workspace": {
                "source_root": "/tmp/source",
                "head": head,
                "branch": null,
                "upstream": null,
                "remote_url": null,
                "base": null,
                "bundle": "none",
                "include_ignored": false
            },
            "session": null,
            "warnings": []
        })
    }

    #[test]
    fn hostile_manifest_ids_and_commits_are_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let head = "a".repeat(40);
        for manifest in [
            hostile_manifest("../escape", &head),
            hostile_manifest("valid-id", "not-a-commit"),
        ] {
            let package = package_with_manifest(manifest, temp.path());
            assert!(inspect(&package).is_err());
        }
    }

    #[test]
    fn remote_url_credentials_are_not_written_to_the_manifest() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        run(&root, &["init", "-q"]);
        std::fs::write(root.join("tracked.txt"), "one\n").unwrap();
        run(&root, &["add", "tracked.txt"]);
        commit(&root, "initial");
        run(
            &root,
            &[
                "remote",
                "add",
                "origin",
                "https://token:secret@example.com/org/repo.git",
            ],
        );
        let package = temp.path().join("session.hlhandoff");
        let summary = create(
            &root,
            &package,
            CreateOptions {
                full_history: true,
                include_ignored: false,
                transcript: None,
            },
        )
        .unwrap();
        let remote = summary.manifest.workspace.remote_url.unwrap();
        assert_eq!(remote, "https://example.com/org/repo.git");
        assert!(!remote.contains("secret"));
    }

    #[test]
    fn handoff_output_inside_the_workspace_is_not_archived_into_itself() {
        let temp = tempfile::tempdir().unwrap();
        let root = repository(temp.path());
        let package = root.join("self.hlhandoff");
        create(
            &root,
            &package,
            CreateOptions {
                full_history: true,
                include_ignored: false,
                transcript: None,
            },
        )
        .unwrap();
        let target = temp.path().join("restored-self");
        restore(
            &package,
            &RestoreOptions {
                target: target.clone(),
                repository: None,
                cache_dir: temp.path().join("cache"),
                transcript_dir: temp.path().join("transcripts"),
                force: false,
            },
        )
        .unwrap();
        assert!(!target.join("self.hlhandoff").exists());
    }

    #[test]
    fn incremental_handoff_uses_a_small_bundle_when_history_is_shared() {
        let temp = tempfile::tempdir().unwrap();
        let root = repository(temp.path());
        let default_branch = git_stdout(&root, &["branch", "--show-current"]).unwrap();
        let upstream = format!("origin/{default_branch}");
        run(&root, &["checkout", "-qb", "feature"]);
        run(
            &root,
            &["branch", "--set-upstream-to", &upstream, "feature"],
        );
        std::fs::write(root.join("feature.txt"), "feature\n").unwrap();
        run(&root, &["add", "feature.txt"]);
        commit(&root, "feature");
        let package = temp.path().join("incremental.hlhandoff");
        let summary = create(
            &root,
            &package,
            CreateOptions {
                full_history: false,
                include_ignored: false,
                transcript: None,
            },
        )
        .unwrap();
        assert_eq!(summary.manifest.workspace.bundle, BundleMode::Incremental);
        let section = section_info(&summary.sections, SECTION_BUNDLE).unwrap();
        assert!(section.compressed_len < 4096, "{}", section.compressed_len);
    }

    #[test]
    fn incremental_handoff_restores_in_a_fresh_cache() {
        let temp = tempfile::tempdir().unwrap();
        let root = repository(temp.path());
        let default_branch = git_stdout(&root, &["branch", "--show-current"]).unwrap();
        let upstream = format!("origin/{default_branch}");
        run(&root, &["checkout", "-qb", "feature"]);
        run(
            &root,
            &["branch", "--set-upstream-to", &upstream, "feature"],
        );
        std::fs::write(root.join("feature.txt"), "feature\n").unwrap();
        run(&root, &["add", "feature.txt"]);
        commit(&root, "feature");
        std::fs::write(root.join("tracked.txt"), "one\nchanged\n").unwrap();
        std::fs::write(root.join("scratch.txt"), "scratch\n").unwrap();
        let package = temp.path().join("incremental.hlhandoff");
        create(
            &root,
            &package,
            CreateOptions {
                full_history: false,
                include_ignored: false,
                transcript: None,
            },
        )
        .unwrap();
        let target = temp.path().join("restored-incremental");
        let restored = restore(
            &package,
            &RestoreOptions {
                target: target.clone(),
                repository: None,
                cache_dir: temp.path().join("fresh-cache"),
                transcript_dir: temp.path().join("transcripts"),
                force: false,
            },
        )
        .unwrap();
        assert!(restored.branch.starts_with("handoff/"));
        #[cfg(target_os = "macos")]
        assert!(
            restored
                .repository
                .join(".git/hl-checkout-cache-v2")
                .is_dir()
                || restored.repository.join("hl-checkout-cache-v2").is_dir()
        );
        assert_eq!(
            std::fs::read_to_string(target.join("feature.txt")).unwrap(),
            "feature\n"
        );
        assert_eq!(
            std::fs::read_to_string(target.join("tracked.txt")).unwrap(),
            "one\nchanged\n"
        );
        assert_eq!(
            std::fs::read_to_string(target.join("scratch.txt")).unwrap(),
            "scratch\n"
        );
        let second = restore(
            &package,
            &RestoreOptions {
                target: temp.path().join("restored-incremental-second"),
                repository: None,
                cache_dir: temp.path().join("fresh-cache"),
                transcript_dir: temp.path().join("transcripts"),
                force: false,
            },
        )
        .unwrap();
        assert_ne!(restored.branch, second.branch);
    }

    #[test]
    fn archive_restore_rejects_path_traversal() {
        let temp = tempfile::tempdir().unwrap();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(ARCHIVE_MAGIC);
        bytes.push(1);
        bytes.extend_from_slice(&3u32.to_be_bytes());
        bytes.extend_from_slice(b"x/y");
        bytes.extend_from_slice(&0o644u64.to_be_bytes());
        bytes.extend_from_slice(&1u64.to_be_bytes());
        bytes.push(b'x');
        bytes.push(0);
        let mut warnings = Vec::new();
        let error =
            restore_untracked_archive(&mut bytes.as_slice(), temp.path(), false, &mut warnings);
        assert!(error.is_ok());
        let mut evil = Vec::new();
        evil.extend_from_slice(ARCHIVE_MAGIC);
        evil.push(1);
        evil.extend_from_slice(&9u32.to_be_bytes());
        evil.extend_from_slice(b"../escape");
        evil.extend_from_slice(&0o644u64.to_be_bytes());
        evil.extend_from_slice(&1u64.to_be_bytes());
        evil.push(b'x');
        evil.push(0);
        let error =
            restore_untracked_archive(&mut evil.as_slice(), temp.path(), false, &mut warnings)
                .unwrap_err();
        assert!(error.contains("unsafe path"));
    }

    #[cfg(unix)]
    #[test]
    fn archive_restore_rejects_writes_through_existing_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("/", temp.path().join("link")).unwrap();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(ARCHIVE_MAGIC);
        bytes.push(1);
        bytes.extend_from_slice(&10u32.to_be_bytes());
        bytes.extend_from_slice(b"link/x.txt");
        bytes.extend_from_slice(&0o644u64.to_be_bytes());
        bytes.extend_from_slice(&1u64.to_be_bytes());
        bytes.push(b'x');
        bytes.push(0);
        let mut warnings = Vec::new();
        let error =
            restore_untracked_archive(&mut bytes.as_slice(), temp.path(), false, &mut warnings)
                .unwrap_err();
        assert!(error.contains("crosses a symbolic link"));
    }

    #[test]
    fn archive_restore_rejects_symlink_escape_writes() {
        let temp = tempfile::tempdir().unwrap();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(ARCHIVE_MAGIC);
        bytes.push(2);
        bytes.extend_from_slice(&4u32.to_be_bytes());
        bytes.extend_from_slice(b"link");
        bytes.extend_from_slice(&0o777u64.to_be_bytes());
        bytes.extend_from_slice(&1u64.to_be_bytes());
        bytes.extend_from_slice(b"/");
        bytes.push(1);
        bytes.extend_from_slice(&10u32.to_be_bytes());
        bytes.extend_from_slice(b"link/x.txt");
        bytes.extend_from_slice(&0o644u64.to_be_bytes());
        bytes.extend_from_slice(&1u64.to_be_bytes());
        bytes.push(b'x');
        bytes.push(0);
        let mut warnings = Vec::new();
        let error =
            restore_untracked_archive(&mut bytes.as_slice(), temp.path(), false, &mut warnings)
                .unwrap_err();
        assert!(error.contains("escapes the worktree"));
    }

    #[test]
    fn transcript_events_writer_round_trips_portable_roles() {
        let events = vec![
            hl_core::AgentEvent::UserMessage("question".into()),
            hl_core::AgentEvent::TextDelta("answer".into()),
            hl_core::AgentEvent::Compacted {
                summary: "summary".into(),
                before_tokens: Some(10),
                after_tokens: Some(4),
            },
        ];
        let mut bytes = Vec::new();
        write_transcript_events(&mut bytes, "demo", Path::new("/tmp/demo"), &events).unwrap();
        let parsed = parse_transcript_events_reader(bytes.as_slice()).unwrap();
        assert!(parsed.iter().any(|event| matches!(
            event,
            hl_core::AgentEvent::UserMessage(text) if text == "question"
        )));
        assert!(parsed.iter().any(|event| matches!(
            event,
            hl_core::AgentEvent::TextDelta(text) if text == "answer"
        )));
        assert!(parsed.iter().any(|event| matches!(
            event,
            hl_core::AgentEvent::Compacted { summary, .. } if summary == "summary"
        )));
    }

    #[test]
    fn transcript_package_copy_is_bounded_to_complete_recent_lines() {
        let mut input = String::new();
        for index in 0..1800 {
            input.push_str(&format!("{{\"role\":\"user\",\"text\":\"message-{index:04}-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"}}\n"));
        }
        let mut output = Vec::new();
        let copied =
            copy_transcript_bounded(&mut io::Cursor::new(input.as_bytes()), &mut output).unwrap();
        assert!(copied <= MAX_TRANSCRIPT_PACKAGE_BYTES as u64);
        assert_eq!(copied as usize, output.len());
        assert!(output.ends_with(b"\n"));
        assert!(String::from_utf8_lossy(&output).contains("message-1799"));
        assert!(!String::from_utf8_lossy(&output).contains("message-0000"));
        let text = String::from_utf8(output).unwrap();
        assert!(
            text.lines()
                .all(|line| serde_json::from_str::<serde_json::Value>(line).is_ok())
        );
    }

    #[test]
    fn transcript_context_keeps_recent_user_and_assistant_text_bounded() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("transcript.jsonl");
        std::fs::write(
            &path,
            concat!(
                "{\"type\":\"session\",\"title\":\"demo\"}\n",
                "{\"role\":\"user\",\"text\":\"old question\"}\n",
                "{\"role\":\"assistant\",\"text\":\"old answer\"}\n",
                "{\"role\":\"user\",\"text\":\"new question\"}\n",
                "{\"role\":\"assistant\",\"text\":\"new answer\"}\n"
            ),
        )
        .unwrap();

        let context = transcript_context(&path, 90).unwrap().unwrap();

        assert!(context.contains("new question"));
        assert!(context.contains("new answer"));
        assert!(context.chars().count() <= 90);
    }

    #[test]
    fn transcript_events_parse_portable_jsonl_roles() {
        let events = parse_transcript_events_reader(
            concat!(
                "{\"type\":\"session\",\"title\":\"demo\"}\n",
                "{\"role\":\"user\",\"text\":\"question\"}\n",
                "{\"role\":\"assistant\",\"text\":\"answer\"}\n"
            )
            .as_bytes(),
        )
        .unwrap();

        assert_eq!(
            events,
            vec![
                hl_core::AgentEvent::UserMessage("question".into()),
                hl_core::AgentEvent::TextDelta("answer".into())
            ]
        );
    }

    #[test]
    fn inbox_records_round_trip_and_update_state() {
        let temp = tempfile::tempdir().unwrap();
        let worktree = temp.path().join("worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        let transcript = temp.path().join("transcript.jsonl");
        std::fs::write(&transcript, "{}\n").unwrap();
        let inbox = temp.path().join("inbox");
        let record = HandoffInboxRecord {
            version: 1,
            id: "abc-123".into(),
            title: "demo".into(),
            provider: Some("claude".into()),
            worktree,
            transcript,
            received_at: Utc::now(),
            archived: false,
            deleted: false,
        };
        write_inbox_record(&inbox, &record).unwrap();

        assert_eq!(read_inbox_records(&inbox), vec![record.clone()]);
        update_inbox_record(&inbox, "abc-123", Some(true), Some(true)).unwrap();
        let updated = read_inbox_records(&inbox).remove(0);
        assert!(updated.archived);
        assert!(updated.deleted);
    }
}

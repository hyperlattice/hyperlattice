use crate::paths::Paths;
use crate::prefs::Prefs;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

const FORMAT: &str = "hyperlattice-settings-v1";
const MAX_BUNDLE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Bundle {
    format: String,
    files: Vec<File>,
}

#[derive(Serialize, Deserialize)]
struct File {
    path: String,
    contents: String,
}

#[derive(Serialize, Deserialize)]
struct RecoveryJournal {
    state: String,
    entries: Vec<RecoveryEntry>,
}

#[derive(Serialize, Deserialize)]
struct RecoveryEntry {
    target: PathBuf,
    backup: Option<PathBuf>,
}

struct PreparedFile {
    target: PathBuf,
    backup: Option<PathBuf>,
    temporary: Option<tempfile::NamedTempFile>,
    moved: bool,
    written: bool,
}

pub fn export(paths: &Paths, output: &Path, force: bool) -> io::Result<usize> {
    if output.exists() && !force {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} exists; pass --force to replace it", output.display()),
        ));
    }
    let mut files = Vec::new();
    collect_file(
        &paths.keybindings(),
        Path::new("config/keybindings.toml"),
        &mut files,
    )?;
    collect_prefs(&paths.prefs(), &mut files)?;
    collect_file(
        &paths.data.join("agent-options.json"),
        Path::new("data/agent-options.json"),
        &mut files,
    )?;
    let themes = paths.config.join("themes");
    if fs::symlink_metadata(&themes)
        .map(|metadata| metadata.file_type().is_dir())
        .unwrap_or(false)
    {
        collect_themes(&themes, Path::new("config/themes"), &mut files)?;
    }
    let count = files.len();
    let bundle = Bundle {
        format: FORMAT.into(),
        files,
    };
    let text = serde_json::to_string_pretty(&bundle)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if text.len() as u64 > MAX_BUNDLE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "settings export exceeds the 4 MiB bundle limit",
        ));
    }
    fs::write(output, text)?;
    Ok(count)
}

pub fn import(paths: &Paths, input: &Path, force: bool) -> io::Result<usize> {
    let _lock = lock_import(paths)?;
    recover_incomplete_import_unlocked(paths)?;
    let bytes = read_limited(input, MAX_BUNDLE_BYTES)?;
    let bundle: Bundle = serde_json::from_slice(&bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if bundle.format != FORMAT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a Hyperlattice settings export",
        ));
    }
    let mut decoded = Vec::new();
    let mut targets = HashSet::new();
    for file in bundle.files {
        let target = target_path(paths, &file.path)?;
        if !targets.insert(target.clone()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("duplicate export path {}", file.path),
            ));
        }
        if let Ok(metadata) = fs::symlink_metadata(&target) {
            if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
                return Err(unsafe_path());
            }
            if !force {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "{} exists; pass --force to replace exported settings",
                        target.display()
                    ),
                ));
            }
        }
        let contents = base64::engine::general_purpose::STANDARD
            .decode(file.contents)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        if contents.len() as u64 > MAX_FILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} exceeds the settings size limit", file.path),
            ));
        }
        let contents = portable_contents(&file.path, contents)?;
        decoded.push((target, contents));
    }
    write_with_rollback(paths, &decoded)?;
    Ok(decoded.len())
}

fn collect_file(source: &Path, relative: &Path, files: &mut Vec<File>) -> io::Result<()> {
    if !source.is_file() {
        return Ok(());
    }
    push_file(source, relative, files)
}

fn collect_prefs(source: &Path, files: &mut Vec<File>) -> io::Result<()> {
    if !source.is_file() {
        return Ok(());
    }
    let contents = read_limited(source, MAX_FILE_BYTES)?;
    let Ok(mut prefs) = toml::from_str::<Prefs>(&String::from_utf8_lossy(&contents)) else {
        return Ok(());
    };
    prefs.collapsed_projects.clear();
    prefs.pinned_sessions.clear();
    prefs.session_order.clear();
    prefs.project_order.clear();
    prefs.session_groups.clear();
    prefs.session_resume_ids.clear();
    prefs.session_split_resume_ids.clear();
    prefs.session_group_order.clear();
    prefs.collapsed_session_groups.clear();
    prefs.project_appearances.clear();

    prefs.last_session = None;
    prefs.auto_verify.clear();
    let text = toml::to_string(&prefs).map_err(io::Error::other)?;
    files.push(File {
        path: "data/prefs.toml".into(),
        contents: base64::engine::general_purpose::STANDARD.encode(text),
    });
    Ok(())
}

fn push_file(source: &Path, relative: &Path, files: &mut Vec<File>) -> io::Result<()> {
    files.push(File {
        path: relative.to_string_lossy().replace('\\', "/"),
        contents: base64::engine::general_purpose::STANDARD
            .encode(read_limited(source, MAX_FILE_BYTES)?),
    });
    Ok(())
}

fn collect_themes(source: &Path, relative: &Path, files: &mut Vec<File>) -> io::Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let path = entry.path();
        let next = relative.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_themes(&path, &next, files)?;
        } else if file_type.is_file()
            && path
                .extension()
                .is_some_and(|extension| extension == "toml")
        {
            push_file(&path, &next, files)?;
        }
    }
    Ok(())
}

fn read_limited(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} exceeds the settings size limit", path.display()),
        ));
    }
    Ok(bytes)
}

fn portable_contents(path: &str, contents: Vec<u8>) -> io::Result<Vec<u8>> {
    if path != "data/prefs.toml" {
        return Ok(contents);
    }
    let text = String::from_utf8(contents)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let mut prefs: Prefs =
        toml::from_str(&text).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    prefs.collapsed_projects.clear();
    prefs.pinned_sessions.clear();
    prefs.session_order.clear();
    prefs.project_order.clear();
    prefs.session_groups.clear();
    prefs.session_resume_ids.clear();
    prefs.session_split_resume_ids.clear();
    prefs.session_group_order.clear();
    prefs.collapsed_session_groups.clear();
    prefs.project_appearances.clear();

    prefs.last_session = None;
    prefs.auto_verify.clear();
    toml::to_string(&prefs)
        .map(String::into_bytes)
        .map_err(io::Error::other)
}

fn target_path(paths: &Paths, exported: &str) -> io::Result<PathBuf> {
    let relative = PathBuf::from(exported);
    if relative.is_absolute()
        || !relative
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(unsafe_path());
    }
    let (root, rest) = if relative == Path::new("config/keybindings.toml") {
        (&paths.config, Path::new("keybindings.toml"))
    } else if relative == Path::new("data/prefs.toml") {
        (&paths.data, Path::new("prefs.toml"))
    } else if relative == Path::new("data/agent-options.json") {
        (&paths.data, Path::new("agent-options.json"))
    } else if relative.starts_with("config/themes")
        && relative
            .extension()
            .is_some_and(|extension| extension == "toml")
    {
        (
            &paths.config,
            relative.strip_prefix("config").map_err(|_| unsafe_path())?,
        )
    } else {
        return Err(unsafe_path());
    };
    if rest.as_os_str().is_empty() {
        return Err(unsafe_path());
    }
    let mut current = root.clone();
    for component in rest.components() {
        current.push(component.as_os_str());
        if fs::symlink_metadata(&current)
            .map(|metadata| metadata.file_type().is_symlink())
            .unwrap_or(false)
        {
            return Err(unsafe_path());
        }
    }
    let root = root.canonicalize().unwrap_or_else(|_| root.clone());
    Ok(root.join(rest))
}

fn write_with_rollback(paths: &Paths, files: &[(PathBuf, Vec<u8>)]) -> io::Result<()> {
    let mut prepared = Vec::new();
    for (target, contents) in files {
        let parent = target
            .parent()
            .ok_or_else(|| io::Error::other("settings path has no parent"))?;
        fs::create_dir_all(parent)?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        temporary.write_all(contents)?;
        temporary.as_file().sync_all()?;
        let backup = fs::symlink_metadata(target).ok().map(|_| {
            parent.join(format!(
                ".hyperlattice-backup-{}",
                uuid::Uuid::new_v4().as_simple()
            ))
        });
        prepared.push(PreparedFile {
            target: target.clone(),
            backup,
            temporary: Some(temporary),
            moved: false,
            written: false,
        });
    }
    write_journal(paths, "applying", &prepared)?;
    let mut result = Ok(());
    for item in &mut prepared {
        if let Some(backup) = &item.backup {
            if let Err(error) = fs::rename(&item.target, backup) {
                result = Err(error);
                break;
            }
            item.moved = true;
        }
        let Some(temporary) = item.temporary.take() else {
            result = Err(io::Error::other("missing staged settings file"));
            break;
        };
        match temporary.persist(&item.target) {
            Ok(_) => item.written = true,
            Err(error) => {
                result = Err(error.error);
                break;
            }
        }
    }
    if result.is_err() {
        if rollback_prepared(&mut prepared) {
            let _ = fs::remove_file(journal_path(paths));
        }
        return result;
    }
    #[cfg(unix)]
    for item in &prepared {
        if let Some(parent) = item.target.parent()
            && let Err(error) = fs::File::open(parent).and_then(|dir| dir.sync_all())
        {
            if rollback_prepared(&mut prepared) {
                let _ = fs::remove_file(journal_path(paths));
            }
            return Err(error);
        }
    }
    if let Err(error) = write_journal(paths, "completing", &prepared) {
        if rollback_prepared(&mut prepared) {
            let _ = fs::remove_file(journal_path(paths));
        }
        return Err(error);
    }
    for item in &prepared {
        if let Some(backup) = &item.backup {
            let _ = fs::remove_file(backup);
        }
    }
    let _ = fs::remove_file(journal_path(paths));
    Ok(())
}

fn rollback_prepared(prepared: &mut [PreparedFile]) -> bool {
    let mut clean = true;
    for item in prepared.iter_mut().rev() {
        if item.written && remove_file_if_present(&item.target).is_err() {
            clean = false;
        }
        if item.moved
            && let Some(backup) = &item.backup
            && fs::rename(backup, &item.target).is_err()
        {
            clean = false;
        }
    }
    clean
}

fn remove_file_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn remember_error(slot: &mut Option<io::Error>, error: io::Error) {
    if slot.is_none() {
        *slot = Some(error);
    }
}

fn lock_import(paths: &Paths) -> io::Result<fs::File> {
    fs::create_dir_all(&paths.data)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(paths.data.join("settings-import.lock"))?;
    file.lock()?;
    Ok(file)
}

pub fn recover_incomplete_import(paths: &Paths) -> io::Result<()> {
    let _lock = lock_import(paths)?;
    recover_incomplete_import_unlocked(paths)
}

fn recover_incomplete_import_unlocked(paths: &Paths) -> io::Result<()> {
    let path = journal_path(paths);
    let Ok(bytes) = fs::read(&path) else {
        return Ok(());
    };
    let journal: RecoveryJournal = serde_json::from_slice(&bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let mut recovery_error = None;
    match journal.state.as_str() {
        "applying" => {
            for entry in journal.entries.iter().rev() {
                if let Some(backup) = &entry.backup {
                    if backup.exists() {
                        if fs::symlink_metadata(&entry.target)
                            .map(|metadata| {
                                metadata.file_type().is_file() || metadata.file_type().is_symlink()
                            })
                            .unwrap_or(false)
                            && let Err(error) = fs::remove_file(&entry.target)
                        {
                            remember_error(&mut recovery_error, error);
                            continue;
                        }
                        if let Err(error) = fs::rename(backup, &entry.target) {
                            remember_error(&mut recovery_error, error);
                        }
                    }
                } else if fs::symlink_metadata(&entry.target)
                    .map(|metadata| {
                        metadata.file_type().is_file() || metadata.file_type().is_symlink()
                    })
                    .unwrap_or(false)
                    && let Err(error) = fs::remove_file(&entry.target)
                {
                    remember_error(&mut recovery_error, error);
                }
            }
        }
        "completing" => {
            for entry in &journal.entries {
                if let Some(backup) = &entry.backup
                    && let Err(error) = fs::remove_file(backup)
                    && error.kind() != io::ErrorKind::NotFound
                {
                    remember_error(&mut recovery_error, error);
                }
            }
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unknown settings import recovery state",
            ));
        }
    }
    if let Some(error) = recovery_error {
        return Err(error);
    }
    fs::remove_file(path)?;
    Ok(())
}

fn write_journal(paths: &Paths, state: &str, prepared: &[PreparedFile]) -> io::Result<()> {
    fs::create_dir_all(&paths.data)?;
    let mut temporary = tempfile::NamedTempFile::new_in(&paths.data)?;
    let journal = RecoveryJournal {
        state: state.into(),
        entries: prepared
            .iter()
            .map(|item| RecoveryEntry {
                target: item.target.clone(),
                backup: item.backup.clone(),
            })
            .collect(),
    };
    serde_json::to_writer(&mut temporary, &journal)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(journal_path(paths))
        .map_err(|error| error.error)?;
    Ok(())
}

fn journal_path(paths: &Paths) -> PathBuf {
    paths.data.join("settings-import-recovery.json")
}

fn unsafe_path() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "unsafe export path")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(root: &Path) -> Paths {
        Paths {
            config: root.join("config"),
            data: root.join("data"),
        }
    }

    #[test]
    fn settings_round_trip_without_credentials() {
        let source = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        let source_paths = paths(source.path());
        fs::create_dir_all(source_paths.config.join("themes/nested")).unwrap();
        fs::create_dir_all(&source_paths.data).unwrap();
        fs::write(source_paths.config.join("keybindings.toml"), "binds").unwrap();
        fs::write(source_paths.config.join("themes/nested/dark.toml"), "theme").unwrap();
        fs::write(source_paths.config.join("themes/notes.txt"), "not a theme").unwrap();
        fs::write(
            source_paths.data.join("prefs.toml"),
            "theme = \"dark\"\npinned_sessions = [\"00000000-0000-0000-0000-00000000000b\"]\nlast_session = \"00000000-0000-0000-0000-000000000009\"\nauto_verify = [\"/project\"]\n",
        )
        .unwrap();
        fs::write(source_paths.data.join("accounts.toml"), "secrets").unwrap();
        let bundle_path = source.path().join("settings.json");

        let count = export(&source_paths, &bundle_path, false).unwrap();
        assert_eq!(count, 3);
        let text = fs::read_to_string(&bundle_path).unwrap();
        assert!(!text.contains("accounts.toml"));
        assert!(!text.contains("notes.txt"));

        let target_paths = paths(target.path());
        assert_eq!(import(&target_paths, &bundle_path, false).unwrap(), 3);
        assert_eq!(
            fs::read_to_string(target_paths.config.join("keybindings.toml")).unwrap(),
            "binds"
        );
        assert_eq!(
            fs::read_to_string(target_paths.config.join("themes/nested/dark.toml")).unwrap(),
            "theme"
        );
        let prefs = Prefs::load(&target_paths.data.join("prefs.toml"));
        assert_eq!(prefs.theme.as_deref(), Some("dark"));
        assert!(prefs.pinned_sessions.is_empty());
        assert!(prefs.last_session.is_none());
        assert!(prefs.auto_verify.is_empty());
    }

    #[test]
    fn failed_recovery_keeps_the_journal_for_a_later_retry() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let target = paths.data.join("prefs.toml");
        let backup = paths.data.join(".hyperlattice-backup-test");
        fs::create_dir_all(&target).unwrap();
        fs::write(&backup, "old").unwrap();
        let journal = RecoveryJournal {
            state: "applying".into(),
            entries: vec![RecoveryEntry {
                target: target.clone(),
                backup: Some(backup),
            }],
        };
        fs::write(
            journal_path(&paths),
            serde_json::to_string(&journal).unwrap(),
        )
        .unwrap();
        assert!(recover_incomplete_import(&paths).is_err());
        assert!(journal_path(&paths).exists());

        fs::remove_dir(&target).unwrap();
        recover_incomplete_import(&paths).unwrap();
        assert_eq!(fs::read_to_string(target).unwrap(), "old");
        assert!(!journal_path(&paths).exists());
    }

    #[test]
    fn import_recovery_locks_across_processes() {
        use std::time::Duration;
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let lock = lock_import(&paths).unwrap();
        let thread_paths = Paths {
            config: paths.config.clone(),
            data: paths.data.clone(),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            recover_incomplete_import(&thread_paths).unwrap();
            tx.send(()).unwrap();
        });
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
        drop(lock);
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        thread.join().unwrap();
    }

    #[test]
    fn export_rejects_bundles_that_import_would_reject() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        fs::create_dir_all(&paths.config).unwrap();
        fs::create_dir_all(&paths.data).unwrap();
        let large = "x".repeat(900 * 1024);
        fs::write(paths.config.join("keybindings.toml"), &large).unwrap();
        fs::write(paths.data.join("agent-options.json"), &large).unwrap();
        fs::create_dir_all(paths.config.join("themes/a")).unwrap();
        fs::write(paths.config.join("themes/a/one.toml"), &large).unwrap();
        fs::write(paths.config.join("themes/a/two.toml"), &large).unwrap();
        let output = root.path().join("settings.json");
        assert!(export(&paths, &output, true).is_err());
        assert!(!output.exists());
    }

    #[test]
    fn import_replaces_no_directory_and_recovers_interrupted_originals() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        fs::create_dir_all(paths.data.join("prefs.toml")).unwrap();
        let contents = base64::engine::general_purpose::STANDARD.encode("theme = \"dark\"");
        let bundle = root.path().join("settings.json");
        fs::write(
            &bundle,
            format!(
                r#"{{"format":"{FORMAT}","files":[{{"path":"data/prefs.toml","contents":"{contents}"}}]}}"#
            ),
        )
        .unwrap();
        assert!(import(&paths, &bundle, true).is_err());
        assert!(paths.data.join("prefs.toml").is_dir());
        fs::remove_dir(paths.data.join("prefs.toml")).unwrap();

        fs::create_dir_all(&paths.data).unwrap();
        let target = paths.data.join("prefs.toml");
        let backup = paths.data.join(".hyperlattice-backup-test");
        fs::write(&target, "old").unwrap();
        fs::rename(&target, &backup).unwrap();
        let journal = RecoveryJournal {
            state: "applying".into(),
            entries: vec![RecoveryEntry {
                target: target.clone(),
                backup: Some(backup),
            }],
        };
        fs::write(
            journal_path(&paths),
            serde_json::to_string(&journal).unwrap(),
        )
        .unwrap();
        recover_incomplete_import(&paths).unwrap();
        assert_eq!(fs::read_to_string(target).unwrap(), "old");
        assert!(!journal_path(&paths).exists());
    }

    #[test]
    fn import_rejects_account_profiles_and_rollback_restores_overwrites() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let contents = base64::engine::general_purpose::STANDARD.encode("secrets");
        let bundle = root.path().join("accounts.json");
        fs::write(
            &bundle,
            format!(
                r#"{{"format":"{FORMAT}","files":[{{"path":"data/accounts.toml","contents":"{contents}"}}]}}"#
            ),
        )
        .unwrap();
        assert!(import(&paths, &bundle, true).is_err());

        let first = root.path().join("first");
        let blocker = root.path().join("blocker");
        fs::write(&first, "old").unwrap();
        fs::write(&blocker, "not a directory").unwrap();
        assert!(
            write_with_rollback(
                &paths,
                &[
                    (first.clone(), b"new".to_vec()),
                    (blocker.join("child"), b"bad".to_vec()),
                ]
            )
            .is_err()
        );
        assert_eq!(fs::read_to_string(first).unwrap(), "old");
    }

    #[cfg(unix)]
    #[test]
    fn rollback_preserves_hard_links() {
        use std::os::unix::fs::MetadataExt;

        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let first = root.path().join("first");
        let link = root.path().join("link");
        let blocker = root.path().join("blocker");
        fs::write(&first, "old").unwrap();
        fs::hard_link(&first, &link).unwrap();
        let inode = fs::metadata(&first).unwrap().ino();
        fs::write(&blocker, "not a directory").unwrap();
        assert!(
            write_with_rollback(
                &paths,
                &[
                    (first.clone(), b"new".to_vec()),
                    (blocker.join("child"), b"bad".to_vec()),
                ]
            )
            .is_err()
        );
        assert_eq!(fs::metadata(&first).unwrap().ino(), inode);
        assert_eq!(fs::metadata(&link).unwrap().ino(), inode);
    }

    #[cfg(unix)]
    #[test]
    fn export_does_not_follow_theme_symlinks() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let secret = root.path().join("secret.toml");
        fs::write(&secret, "secret").unwrap();
        fs::create_dir_all(paths.config.join("themes")).unwrap();
        std::os::unix::fs::symlink(&secret, paths.config.join("themes/link.toml")).unwrap();
        let output = root.path().join("settings.json");
        export(&paths, &output, false).unwrap();
        assert!(!fs::read_to_string(output).unwrap().contains("secret"));
    }

    #[cfg(unix)]
    #[test]
    fn exact_settings_symlinks_export_but_linked_theme_roots_do_not() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        fs::create_dir_all(&paths.config).unwrap();
        fs::create_dir_all(&paths.data).unwrap();
        let real_keys = root.path().join("real-keybindings.toml");
        fs::write(&real_keys, "binds").unwrap();
        std::os::unix::fs::symlink(&real_keys, paths.config.join("keybindings.toml")).unwrap();
        let shared = root.path().join("shared");
        fs::create_dir_all(&shared).unwrap();
        fs::write(shared.join("other.toml"), "unrelated").unwrap();
        std::os::unix::fs::symlink(&shared, paths.config.join("themes")).unwrap();
        let output = root.path().join("settings.json");
        assert_eq!(export(&paths, &output, false).unwrap(), 1);
        let exported = fs::read_to_string(output).unwrap();
        assert!(!exported.contains("unrelated"));
    }

    #[cfg(unix)]
    #[test]
    fn import_rejects_symlinked_theme_parents() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let outside = root.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&paths.config).unwrap();
        std::os::unix::fs::symlink(&outside, paths.config.join("themes")).unwrap();
        let contents = base64::engine::general_purpose::STANDARD.encode("theme");
        let bundle = root.path().join("theme.json");
        fs::write(
            &bundle,
            format!(
                r#"{{"format":"{FORMAT}","files":[{{"path":"config/themes/evil.toml","contents":"{contents}"}}]}}"#
            ),
        )
        .unwrap();
        assert!(import(&paths, &bundle, true).is_err());
        assert!(!outside.join("evil.toml").exists());
    }

    #[test]
    fn import_rejects_traversal_and_existing_files() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let bundle_path = root.path().join("bad.json");
        let contents = base64::engine::general_purpose::STANDARD.encode("bad");
        fs::write(
            &bundle_path,
            format!(
                r#"{{"format":"{FORMAT}","files":[{{"path":"config/../evil","contents":"{contents}"}}]}}"#
            ),
        )
        .unwrap();
        assert!(import(&paths, &bundle_path, false).is_err());

        fs::create_dir_all(&paths.config).unwrap();
        fs::write(paths.config.join("keybindings.toml"), "old").unwrap();
        let good_path = root.path().join("good.json");
        fs::write(
            &good_path,
            format!(
                r#"{{"format":"{FORMAT}","files":[{{"path":"config/keybindings.toml","contents":"{contents}"}}]}}"#
            ),
        )
        .unwrap();
        assert!(import(&paths, &good_path, false).is_err());
        import(&paths, &good_path, true).unwrap();
        assert_eq!(
            fs::read_to_string(paths.config.join("keybindings.toml")).unwrap(),
            "bad"
        );
    }
}

use crate::paths::Paths;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

const FORMAT: &str = "hyperlattice-settings-v1";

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
    collect_file(&paths.prefs(), Path::new("data/prefs.toml"), &mut files)?;
    collect_file(
        &paths.data.join("agent-options.json"),
        Path::new("data/agent-options.json"),
        &mut files,
    )?;
    let themes = paths.config.join("themes");
    if themes.is_dir() {
        collect_themes(&themes, Path::new("config/themes"), &mut files)?;
    }
    let count = files.len();
    let bundle = Bundle {
        format: FORMAT.into(),
        files,
    };
    let text = serde_json::to_string_pretty(&bundle)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    fs::write(output, text)?;
    Ok(count)
}

pub fn import(paths: &Paths, input: &Path, force: bool) -> io::Result<usize> {
    let text = fs::read_to_string(input)?;
    let bundle: Bundle = serde_json::from_str(&text)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if bundle.format != FORMAT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a Hyperlattice settings export",
        ));
    }
    let mut decoded = Vec::new();
    for file in bundle.files {
        let target = target_path(paths, &file.path)?;
        if target.exists() && !force {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "{} exists; pass --force to replace exported settings",
                    target.display()
                ),
            ));
        }
        let contents = base64::engine::general_purpose::STANDARD
            .decode(file.contents)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        decoded.push((target, contents));
    }
    for (target, contents) in &decoded {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(target, contents)?;
    }
    Ok(decoded.len())
}

fn collect_file(source: &Path, relative: &Path, files: &mut Vec<File>) -> io::Result<()> {
    let Ok(metadata) = fs::symlink_metadata(source) else {
        return Ok(());
    };
    if !metadata.file_type().is_file() {
        return Ok(());
    }
    files.push(File {
        path: relative.to_string_lossy().replace('\\', "/"),
        contents: base64::engine::general_purpose::STANDARD.encode(fs::read(source)?),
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
            collect_file(&path, &next, files)?;
        }
    }
    Ok(())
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
    if let Ok(rest) = relative.strip_prefix("config") {
        if rest.as_os_str().is_empty() {
            return Err(unsafe_path());
        }
        return Ok(paths.config.join(rest));
    }
    if let Ok(rest) = relative.strip_prefix("data") {
        if rest.as_os_str().is_empty() {
            return Err(unsafe_path());
        }
        return Ok(paths.data.join(rest));
    }
    Err(unsafe_path())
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
        fs::write(source_paths.data.join("prefs.toml"), "prefs").unwrap();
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
        assert_eq!(
            fs::read_to_string(target_paths.data.join("prefs.toml")).unwrap(),
            "prefs"
        );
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

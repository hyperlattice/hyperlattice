use std::borrow::Cow;
use std::path::Path;

#[cfg(target_os = "macos")]
use std::path::PathBuf;
#[cfg(target_os = "macos")]
use unicode_normalization::UnicodeNormalization;

#[cfg(target_os = "macos")]
fn unicode_form_strings_are_aliases(nfc: &str, nfd: &str) -> bool {
    use std::os::unix::fs::MetadataExt;

    let Ok(nfc_meta) = std::fs::metadata(nfc) else {
        return false;
    };
    let Ok(nfd_meta) = std::fs::metadata(nfd) else {
        return false;
    };
    nfc_meta.dev() == nfd_meta.dev() && nfc_meta.ino() == nfd_meta.ino()
}

// APFS, HFS+, exFAT, and FAT compare canonically equivalent Unicode names
// while preserving or normalizing their spelling. Other filesystems stay exact
// unless metadata proves an alias.
#[cfg(target_os = "macos")]
fn unicode_normalization_insensitive_volume(path: &Path) -> bool {
    let mut probe = Some(path);
    while let Some(candidate) = probe {
        if let Ok(stats) = nix::sys::statfs::statfs(candidate) {
            return matches!(
                stats.filesystem_type_name(),
                "apfs" | "hfs" | "exfat" | "msdos"
            );
        }
        probe = candidate.parent();
    }
    false
}

/// Reconstruct the spelling used on disk for an existing absolute path without
/// resolving symlinks. `std::fs::canonicalize` also resolves symlinks, which
/// would merge distinct textual project locations; this only corrects filename
/// casing/Unicode spelling when the directory entry is unambiguous.
#[cfg(target_os = "macos")]
pub fn disk_spelling_path(path: &Path) -> Cow<'_, Path> {
    if !path.is_absolute() || std::fs::metadata(path).is_err() {
        return Cow::Borrowed(path);
    }

    fn comparison_key(text: &str) -> String {
        text.nfc().flat_map(char::to_lowercase).collect()
    }
    fn same_shape(left: &Path, right: &Path) -> bool {
        let mut left_parts = left.components();
        let mut right_parts = right.components();
        loop {
            match (left_parts.next(), right_parts.next()) {
                (None, None) => return true,
                (
                    Some(std::path::Component::Normal(left)),
                    Some(std::path::Component::Normal(right)),
                ) => {
                    let (Some(left_text), Some(right_text)) = (left.to_str(), right.to_str())
                    else {
                        return false;
                    };
                    if comparison_key(left_text) != comparison_key(right_text) {
                        return false;
                    }
                }
                (Some(std::path::Component::RootDir), Some(std::path::Component::RootDir)) => {}
                _ => return false,
            }
        }
    }

    // Native realpath corrects case/Unicode spelling on macOS. Accept it only
    // when it has the input's shape; a symlinked input falls back to the
    // component reconstruction below so symlink identity is not collapsed.
    if let Ok(canonical) = path.canonicalize()
        && same_shape(path, &canonical)
    {
        return if canonical == path {
            Cow::Borrowed(path)
        } else {
            Cow::Owned(canonical)
        };
    }

    let mut current = PathBuf::from("/");
    for component in path.components() {
        let std::path::Component::Normal(part) = component else {
            if matches!(component, std::path::Component::RootDir) {
                continue;
            }
            return Cow::Borrowed(path);
        };
        let Some(target_text) = part.to_str() else {
            return Cow::Borrowed(path);
        };
        let target_key = comparison_key(target_text);
        let Ok(entries) = std::fs::read_dir(&current) else {
            return Cow::Borrowed(path);
        };
        let mut exact = None;
        let mut alias = None;
        let mut alias_count = 0usize;
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name == part {
                exact = Some(name);
                break;
            }
            if let Some(name_text) = name.to_str()
                && comparison_key(name_text) == target_key
            {
                alias_count += 1;
                if alias.is_none() {
                    alias = Some(name);
                }
            }
        }
        let Some(name) = exact.or(if alias_count == 1 { alias } else { None }) else {
            return Cow::Borrowed(path);
        };
        current.push(name);
    }
    if current == path {
        Cow::Borrowed(path)
    } else {
        Cow::Owned(current)
    }
}

#[cfg(not(target_os = "macos"))]
pub fn disk_spelling_path(path: &Path) -> Cow<'_, Path> {
    Cow::Borrowed(path)
}

/// Whether the NFC and NFD spellings of this path currently identify the same
/// filesystem object. ASCII-only paths have no meaningful Unicode distinction.
#[cfg(target_os = "macos")]
pub fn unicode_forms_are_equivalent(path: &Path) -> bool {
    let Some(text) = path.to_str() else {
        return false;
    };
    if text.is_ascii() {
        return true;
    }
    let normalized = text.nfc().collect::<String>();
    let decomposed = text.nfd().collect::<String>();
    normalized == decomposed
        || unicode_form_strings_are_aliases(&normalized, &decomposed)
        || unicode_normalization_insensitive_volume(path)
}

#[cfg(not(target_os = "macos"))]
pub fn unicode_forms_are_equivalent(_path: &Path) -> bool {
    false
}

/// Return an NFC comparison spelling only when the filesystem proves that the
/// NFC and NFD spellings identify the same object. Distinct files on
/// normalization-sensitive volumes must remain distinct.
#[cfg(target_os = "macos")]
pub fn unicode_comparison_path(path: &Path) -> Cow<'_, Path> {
    let Some(text) = path.to_str() else {
        return Cow::Borrowed(path);
    };
    if text.is_ascii() {
        return Cow::Borrowed(path);
    }
    let normalized = text.nfc().collect::<String>();
    if normalized == text {
        return Cow::Borrowed(path);
    }
    let decomposed = text.nfd().collect::<String>();
    if unicode_form_strings_are_aliases(&normalized, &decomposed)
        || unicode_normalization_insensitive_volume(path)
    {
        Cow::Owned(PathBuf::from(normalized))
    } else {
        Cow::Borrowed(path)
    }
}

#[cfg(not(target_os = "macos"))]
pub fn unicode_comparison_path(path: &Path) -> Cow<'_, Path> {
    Cow::Borrowed(path)
}

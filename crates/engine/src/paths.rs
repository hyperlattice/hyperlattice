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

/// Return the canonical spelling for an existing absolute path. Native
/// realpath corrects filename case/Unicode spelling and resolves symlinks, so
/// all textual spellings of the same project directory share one identity.
#[cfg(target_os = "macos")]
pub fn disk_spelling_path(path: &Path) -> Cow<'_, Path> {
    if !path.is_absolute() {
        return Cow::Borrowed(path);
    }
    match path.canonicalize() {
        Ok(canonical) if canonical != path => Cow::Owned(canonical),
        Ok(_) => Cow::Borrowed(path),
        Err(_) => Cow::Borrowed(path),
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
        || unicode_normalization_insensitive_volume(path)
        || unicode_form_strings_are_aliases(&normalized, &decomposed)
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
    if unicode_normalization_insensitive_volume(path)
        || unicode_form_strings_are_aliases(&normalized, &decomposed)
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

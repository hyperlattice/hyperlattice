use std::path::{Path, PathBuf};

pub fn identity_text(path: &Path) -> String {
    let text = path.to_string_lossy();
    let trimmed = text.trim_end_matches(['/', '\\']);
    let text = if path.file_name().is_some() {
        trimmed
    } else {
        text.as_ref()
    };
    if cfg!(windows) {
        text.replace('/', "\\").to_lowercase()
    } else if cfg!(target_os = "macos") {
        use unicode_normalization::UnicodeNormalization as _;
        text.nfc().collect()
    } else {
        text.to_owned()
    }
}

pub fn strip_prefix_equivalent(path: &Path, root: &Path) -> Option<PathBuf> {
    if let Ok(relative) = path.strip_prefix(root) {
        return Some(relative.to_path_buf());
    }
    if !cfg!(target_os = "macos") {
        return None;
    }
    let mut path_components = path.components();
    for root_component in root.components() {
        let path_component = path_components.next()?;
        if !equivalent(
            Path::new(path_component.as_os_str()),
            Path::new(root_component.as_os_str()),
        ) {
            return None;
        }
    }
    let mut relative = PathBuf::new();
    for component in path_components {
        relative.push(identity_text(Path::new(component.as_os_str())));
    }
    Some(relative)
}

pub fn equivalent(left: &Path, right: &Path) -> bool {
    left == right || (cfg!(target_os = "macos") && identity_text(left) == identity_text(right))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_separators_do_not_change_identity() {
        assert_eq!(
            identity_text(Path::new("/tmp/project/")),
            if cfg!(windows) {
                r"\tmp\project"
            } else {
                "/tmp/project"
            }
        );
    }

    #[test]
    fn filesystem_root_keeps_its_identity() {
        assert_eq!(identity_text(Path::new("/")), std::path::MAIN_SEPARATOR_STR);
        assert!(!equivalent(Path::new("/"), Path::new("")));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn strip_prefix_equivalent_matches_unicode_components() {
        let root = Path::new("/tmp/e\u{301}root");
        let path = Path::new("/tmp/\u{e9}root/target/output.txt");
        assert_eq!(
            strip_prefix_equivalent(path, root).as_deref(),
            Some(Path::new("target/output.txt"))
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn unicode_normalization_forms_are_equivalent() {
        let nfd = Path::new("/tmp/e\u{301}");
        let nfc = Path::new("/tmp/\u{e9}");
        assert!(equivalent(nfc, nfd));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn unicode_normalization_forms_stay_distinct_elsewhere() {
        let nfd = Path::new("/tmp/e\u{301}");
        let nfc = Path::new("/tmp/\u{e9}");
        assert!(!equivalent(nfc, nfd));
    }
}

use std::fs;
use std::path::{Path, PathBuf};

fn production_source(path: &Path) -> String {
    let source = fs::read_to_string(path).unwrap();
    source
        .find("#[cfg(test)]")
        .map_or(source.clone(), |index| source[..index].to_owned())
}

fn source_files() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    let mut pending = vec![root];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

fn function_body(source: &str, start: usize) -> &str {
    let open = source[start..].find('{').unwrap() + start;
    let mut depth = 0usize;
    for (offset, ch) in source[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[open..open + offset + ch.len_utf8()];
                }
            }
            _ => {}
        }
    }
    panic!("unclosed function body")
}

#[test]
fn widgets_do_not_construct_literal_colors() {
    let allowed = ["src/theme.rs", "src/output.rs", "src/terminal/mod.rs"];
    for path in source_files() {
        let normalized = path.to_string_lossy().replace('\\', "/");
        if allowed.iter().any(|allowed| normalized.ends_with(allowed)) {
            continue;
        }
        let source = production_source(&path);
        let mut rest = source.as_str();
        while let Some(index) = rest.find("Color::") {
            let after = &rest[index + "Color::".len()..];
            if after
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_uppercase())
            {
                panic!(
                    "{} constructs a literal color outside theme boundaries",
                    path.display()
                );
            }
            rest = after;
        }
    }
}

#[test]
fn update_functions_do_not_perform_io() {
    let forbidden = [
        "std::fs",
        "std::process",
        "std::env",
        "std::net",
        "std::io",
        "tokio::fs",
        "tokio::process",
        "clipboard::copy_text",
        "clipboard::read",
    ];
    for path in source_files() {
        let source = production_source(&path);
        let mut rest = source.as_str();
        while let Some(index) = rest.find("pub fn update(") {
            let absolute = source.len() - rest.len() + index;
            let body = function_body(&source, absolute);
            for token in forbidden {
                assert!(
                    !body.contains(token),
                    "{} update performs IO through {token}",
                    path.display()
                );
            }
            rest = &rest[index + "pub fn update(".len()..];
        }
    }
}

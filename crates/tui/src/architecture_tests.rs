use crate::commands::Registry;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::fs;
use std::path::{Path, PathBuf};

fn rust_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

fn production_source(path: &Path) -> String {
    let source = fs::read_to_string(path).unwrap();
    source.split("#[cfg(test)]").next().unwrap().to_owned()
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap()
        .to_string_lossy()
        .replace('\\', "/")
}

fn scan_files(root: &Path, files: &[PathBuf], needles: &[&str], exempt: &[&str]) -> Vec<String> {
    let mut violations = Vec::new();
    for file in files {
        let relative = relative(root, file);
        if relative == "architecture_tests.rs" || exempt.contains(&relative.as_str()) {
            continue;
        }
        for (index, line) in production_source(file).lines().enumerate() {
            if let Some(needle) = needles.iter().find(|needle| line.contains(*needle)) {
                violations.push(format!(
                    "{relative}:{} contains {needle}: {line}",
                    index + 1
                ));
            }
        }
    }
    violations
}

fn command_literals(source: &str) -> Vec<&str> {
    let mut literals = Vec::new();
    for line in source.lines() {
        if line.contains("process::Command") {
            continue;
        }
        for pattern in ["Command::new(\"", "Command::with_arg(\""] {
            let mut rest = line;
            while let Some(start) = rest.find(pattern) {
                let after = &rest[start + pattern.len()..];
                if let Some(end) = after.find('"') {
                    literals.push(&after[..end]);
                    rest = &after[end + 1..];
                } else {
                    break;
                }
            }
        }
    }
    literals
}

#[test]
fn engine_protocol_is_serializable() {
    fn assert_protocol<T: Serialize + DeserializeOwned>() {}
    assert_protocol::<hl_core::EngineCommand>();
    assert_protocol::<hl_core::EngineEvent>();
}

#[test]
fn core_domain_types_stay_io_free() {
    let core = Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/src");
    let files = rust_files(&core);
    let violations = scan_files(
        &core,
        &files,
        &[
            "std::fs",
            "std::io",
            "std::net",
            "std::process",
            "tokio::",
            "rusqlite",
        ],
        &[],
    );
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

#[test]
fn pure_ui_modules_do_not_perform_io() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let files = rust_files(&src);
    let violations = scan_files(
        &src,
        &files,
        &[
            "std::fs",
            "std::io",
            "std::net",
            "std::process",
            "tokio::fs",
            "tokio::net",
            "tokio::process",
        ],
        &[
            "automation.rs",
            "clipboard.rs",
            "context_cli.rs",
            "context_cli/commands.rs",
            "daemon.rs",
            "export.rs",
            "handoff_cli.rs",
            "headless.rs",
            "hosts.rs",
            "machine.rs",
            "keymap.rs",
            "main.rs",
            "mcp_server.rs",
            "orchestrate/attach.rs",
            "orchestrate/mod.rs",
            "orchestrate/print.rs",
            "orchestrate/spawn.rs",
            "orchestrate/wait.rs",
            "nodes.rs",
            "output.rs",
            "paths.rs",
            "prefs.rs",
            "prompt_history.rs",
            "pull_request.rs",
            "runtime.rs",
            "settings_transfer.rs",
            "setup.rs",
            "theme.rs",
            "transcript/mod.rs",
        ],
    );
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

#[test]
fn widgets_do_not_use_literal_colors() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let files = rust_files(&src);
    let violations = scan_files(
        &src,
        &files,
        &["Color::"],
        &["output.rs", "terminal/mod.rs", "theme.rs"],
    );
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

#[test]
fn session_ui_does_not_branch_on_provider_variants() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let files = rust_files(&src);
    let violations = scan_files(
        &src,
        &files,
        &[
            "ProviderId::Claude",
            "ProviderId::Codex",
            "ProviderId::Cursor",
            "ProviderId::Devin",
        ],
        &["main.rs", "setup.rs"],
    );
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

#[test]
fn hardcoded_command_dispatches_are_registered() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let registry = Registry::builtin();
    let mut violations = Vec::new();
    for file in rust_files(&src) {
        let relative = relative(&src, &file);
        if matches!(relative.as_str(), "architecture_tests.rs" | "setup.rs") {
            continue;
        }
        for id in command_literals(&production_source(&file)) {
            if registry.get(id).is_none() {
                violations.push(format!("{relative} dispatches unregistered command {id}"));
            }
        }
    }
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

#[test]
fn leaf_modules_do_not_dispatch_other_module_updates() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let files = rust_files(&src);
    let violations = scan_files(
        &src,
        &files,
        &["::update("],
        &[
            "app.rs",
            "architecture_tests.rs",
            "runtime.rs",
            "testing.rs",
        ],
    );
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

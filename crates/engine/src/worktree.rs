use crate::process::git_command;
#[cfg(target_os = "macos")]
use sha2::{Digest as _, Sha256};
#[cfg(target_os = "macos")]
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct CreatedWorktree {
    pub warnings: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SubmoduleMode {
    Recursive,
    TopLevel,
    None,
}

struct CheckoutPlan {
    sparse_patterns: Option<Vec<u8>>,
    submodules: SubmoduleMode,
    checkout_workers: String,
    checkout_threshold: String,
    warnings: Vec<String>,
}

impl Default for CheckoutPlan {
    fn default() -> Self {
        Self {
            sparse_patterns: None,
            // Worktree creation is synchronous in the engine, so network submodule
            // clones stay opt-in rather than blocking every project by default.
            submodules: SubmoduleMode::None,
            checkout_workers: "0".to_owned(),
            checkout_threshold: "250".to_owned(),
            warnings: Vec::new(),
        }
    }
}

/// Validate submodule checkouts before removing a worktree. Returns whether
/// populated submodule checkouts require Git's forced worktree removal after
/// these checks. Removal must not deinitialize
/// submodules: linked worktrees share the repository's submodule
/// configuration, and deinitializing from one checkout would erase settings
/// used by the others.
pub fn prepare_for_removal(target: &Path) -> Result<bool, String> {
    let indexed = validate_gitlinks(target, target, 0)?;
    let retained = validate_retained_metadata(target)?;
    Ok(indexed || retained)
}

fn validate_gitlinks(root: &Path, repository: &Path, depth: usize) -> Result<bool, String> {
    if depth > 16 {
        return Err("submodules are nested too deeply to remove safely".to_owned());
    }
    let output = git_command()
        .current_dir(repository)
        .args(["ls-files", "--stage", "-z"])
        .output()
        .map_err(|error| format!("could not inspect worktree submodules: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "could not inspect worktree submodules: {}",
            command_error(&output)
        ));
    }

    let mut requires_force = false;
    for record in output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
    {
        let Some((metadata, path)) = record
            .iter()
            .position(|byte| *byte == b'\t')
            .map(|separator| (&record[..separator], &record[separator + 1..]))
        else {
            continue;
        };
        if !metadata.starts_with(b"160000 ") {
            continue;
        }
        let relative = String::from_utf8(path.to_vec()).map_err(|_| {
            "non-UTF-8 submodule paths are not supported during worktree removal".to_owned()
        })?;
        requires_force |= validate_gitlink(root, repository, &relative, depth)?;
    }
    Ok(requires_force)
}

fn worktree_gitdir(repository: &Path) -> Result<PathBuf, String> {
    let output = git_command()
        .current_dir(repository)
        .args(["rev-parse", "--absolute-git-dir"])
        .output()
        .map_err(|error| format!("could not inspect the worktree metadata: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "could not inspect the worktree metadata: {}",
            command_error(&output)
        ));
    }
    Ok(PathBuf::from(
        String::from_utf8_lossy(&output.stdout).trim().to_owned(),
    ))
}

fn scan_retained_gitdirs(
    dir: &Path,
    depth: usize,
    gitdirs: &mut Vec<PathBuf>,
) -> Result<(), String> {
    if depth > 32 {
        return Err("retained submodule metadata is nested too deeply to remove safely".to_owned());
    }
    if dir.join("HEAD").is_file() && dir.join("config").is_file() {
        gitdirs.push(dir.to_path_buf());
        let nested = dir.join("modules");
        if nested
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.file_type().is_symlink())
        {
            return Err(
                "retained submodule metadata contains a symlink; repair it before removing the worktree"
                    .to_owned(),
            );
        }
        if nested.is_dir() {
            scan_retained_gitdirs(&nested, depth + 1, gitdirs)?;
        }
        return Ok(());
    }
    let entries = std::fs::read_dir(dir)
        .map_err(|error| format!("could not inspect retained submodule metadata: {error}"))?;
    for entry in entries {
        let entry = entry
            .map_err(|error| format!("could not inspect retained submodule metadata: {error}"))?;
        let file_type = entry
            .file_type()
            .map_err(|error| format!("could not inspect retained submodule metadata: {error}"))?;
        if file_type.is_symlink() {
            return Err(
                "retained submodule metadata contains a symlink; repair it before removing the worktree"
                    .to_owned(),
            );
        }
        if file_type.is_dir() {
            scan_retained_gitdirs(&entry.path(), depth + 1, gitdirs)?;
        }
    }
    Ok(())
}

fn validate_retained_metadata(target: &Path) -> Result<bool, String> {
    let modules = worktree_gitdir(target)?.join("modules");
    let Ok(metadata) = modules.symlink_metadata() else {
        return Ok(false);
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(
            "retained submodule metadata is not a directory; repair it before removing the worktree"
                .to_owned(),
        );
    }
    let mut gitdirs = Vec::new();
    scan_retained_gitdirs(&modules, 0, &mut gitdirs)?;
    for gitdir in &gitdirs {
        let relative = gitdir
            .strip_prefix(&modules)
            .unwrap_or(gitdir)
            .display()
            .to_string();
        validate_retained_gitlink(&relative, gitdir)?;
    }
    Ok(!gitdirs.is_empty())
}

fn retained_git_command(gitdir: &Path) -> std::process::Command {
    let mut command = git_command();
    command
        .arg("-c")
        .arg("core.bare=true")
        .arg("--git-dir")
        .arg(gitdir)
        .env("GIT_WORK_TREE", gitdir);
    command
}

fn validate_retained_gitlink(relative: &str, gitdir: &Path) -> Result<(), String> {
    for operation in [
        "rebase-merge",
        "rebase-apply",
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
    ] {
        if gitdir.join(operation).exists() {
            return Err(format!(
                "submodule {relative} has a Git operation in progress; finish or abort it before removing the worktree"
            ));
        }
    }

    let head = retained_git_command(gitdir)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .map_err(|error| format!("could not inspect submodule {relative}: {error}"))?;
    if !head.status.success() {
        return Err(format!(
            "could not inspect submodule {relative}: {}",
            command_error(&head)
        ));
    }
    let published = retained_git_command(gitdir)
        .args([
            "for-each-ref",
            "--format=%(refname)",
            "--contains",
            "HEAD",
            "refs/remotes",
            "refs/tags",
        ])
        .output()
        .map_err(|error| format!("could not inspect submodule {relative}: {error}"))?;
    if !published.status.success() {
        return Err(format!(
            "could not inspect submodule {relative}: {}",
            command_error(&published)
        ));
    }
    if published.stdout.iter().all(u8::is_ascii_whitespace) {
        return Err(format!(
            "submodule {relative} retains commits not known to be reachable from a remote ref; publish them before removing the worktree"
        ));
    }
    Ok(())
}

fn validate_gitlink(
    root: &Path,
    repository: &Path,
    relative: &str,
    depth: usize,
) -> Result<bool, String> {
    let path = repository.join(relative);
    let Ok(metadata) = path.symlink_metadata() else {
        return Ok(false);
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(format!(
            "submodule {relative} contains a local file or symlink; remove it before removing the worktree"
        ));
    }
    let mut entries = std::fs::read_dir(&path)
        .map_err(|error| format!("could not inspect submodule {relative}: {error}"))?;
    if entries.next().is_none() {
        return Ok(false);
    }
    let git_marker = path.join(".git");
    if git_marker.is_dir() {
        return Err(format!(
            "submodule {relative} has embedded repository metadata; move it with git submodule absorbgitdirs or remove it before removing the worktree"
        ));
    }
    if !git_marker.is_file() {
        return Err(format!(
            "submodule {relative} contains local files but is not initialized; clean it before removing the worktree"
        ));
    }

    let git_dir = git_command()
        .current_dir(&path)
        .args(["rev-parse", "--absolute-git-dir"])
        .output()
        .map_err(|error| format!("could not inspect submodule {relative}: {error}"))?;
    if !git_dir.status.success() {
        return Err(format!(
            "could not inspect submodule {relative}: {}",
            command_error(&git_dir)
        ));
    }
    let git_dir = String::from_utf8_lossy(&git_dir.stdout).trim().to_owned();
    let git_dir = PathBuf::from(git_dir)
        .canonicalize()
        .map_err(|error| format!("could not inspect submodule {relative}: {error}"))?;
    let root = root
        .canonicalize()
        .map_err(|error| format!("could not inspect the worktree: {error}"))?;
    if git_dir.starts_with(&root) {
        return Err(format!(
            "submodule {relative} stores repository metadata inside the worktree; move it with git submodule absorbgitdirs before removal"
        ));
    }

    let status = git_command()
        .current_dir(&path)
        .args([
            "-c",
            "status.showUntrackedFiles=all",
            "status",
            "--porcelain",
            "--untracked-files=all",
        ])
        .output()
        .map_err(|error| format!("could not inspect submodule {relative}: {error}"))?;
    if !status.status.success() {
        return Err(format!(
            "could not inspect submodule {relative}: {}",
            command_error(&status)
        ));
    }
    if !status.stdout.iter().all(u8::is_ascii_whitespace) {
        return Err(format!(
            "submodule {relative} contains local work; clean it before removing the worktree"
        ));
    }

    let published = git_command()
        .current_dir(&path)
        .args([
            "for-each-ref",
            "--format=%(refname)",
            "--contains",
            "HEAD",
            "refs/remotes",
            "refs/tags",
        ])
        .output()
        .map_err(|error| format!("could not inspect submodule {relative}: {error}"))?;
    if !published.status.success() {
        return Err(format!(
            "could not inspect submodule {relative}: {}",
            command_error(&published)
        ));
    }
    if published.stdout.iter().all(u8::is_ascii_whitespace) {
        return Err(format!(
            "submodule {relative} is not known to be reachable from a remote ref; publish it before removing the worktree"
        ));
    }

    validate_gitlinks(&root, &path, depth + 1)?;
    Ok(true)
}

pub fn create(root: &Path, branch: &str, target: &Path) -> Result<CreatedWorktree, String> {
    create_at_commit(root, branch, target, "HEAD")
}

pub fn create_at_commit(
    root: &Path,
    branch: &str,
    target: &Path,
    commit: &str,
) -> Result<CreatedWorktree, String> {
    create_at_commit_impl(root, branch, target, commit, false)
}

/// Create a complete handoff worktree and synchronously snapshot its clean
/// checkout into the macOS clonefile cache before the caller applies any
/// handoff state. Handoffs do not honor committed sparse-checkout or submodule
/// settings: the destination must contain every tracked file needed to apply
/// the transferred edits, and submodule network locations are not trusted
/// implicitly.
pub fn create_at_commit_and_snapshot_cache(
    root: &Path,
    branch: &str,
    target: &Path,
    commit: &str,
) -> Result<CreatedWorktree, String> {
    create_at_commit_impl(root, branch, target, commit, true)
}

fn create_at_commit_impl(
    root: &Path,
    branch: &str,
    target: &Path,
    commit: &str,
    handoff_restore: bool,
) -> Result<CreatedWorktree, String> {
    let resolved;
    let target = if target.is_absolute() {
        target
    } else {
        resolved = std::path::absolute(root.join(target))
            .map_err(|error| format!("could not resolve the worktree target: {error}"))?;
        &resolved
    };
    let (checkout_plan, parallel_config) = std::thread::scope(|scope| {
        let planned = scope.spawn(|| {
            if handoff_restore {
                Ok(CheckoutPlan::default())
            } else {
                checkout_plan(root, commit)
            }
        });
        let parallel_config = checkout_parallel_config(root);
        let checkout_plan = planned
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        (checkout_plan, parallel_config)
    });
    let mut plan = checkout_plan?;
    (plan.checkout_workers, plan.checkout_threshold) = parallel_config;
    let sparse = plan.sparse_patterns.is_some();
    #[cfg(target_os = "macos")]
    {
        if !sparse && let Some(context) = cache_context(root, commit) {
            if let Some(cache) = lookup_cache(root, &context) {
                let created = create_cached(root, branch, target, commit, &context, &cache);
                return finish_created(created, plan, root, branch, target);
            }
            let created = create_direct(
                root,
                branch,
                target,
                commit,
                false,
                &plan.checkout_workers,
                &plan.checkout_threshold,
            );
            if created.is_ok() {
                if handoff_restore {
                    snapshot_clean_checkout(root, &context, target);
                } else {
                    schedule_cache_build(root, &context);
                }
            }
            return finish_created(created, plan, root, branch, target);
        }
    }

    let created = create_direct(
        root,
        branch,
        target,
        commit,
        sparse,
        &plan.checkout_workers,
        &plan.checkout_threshold,
    );
    finish_created(created, plan, root, branch, target)
}

fn finish_created(
    created: Result<(), String>,
    plan: CheckoutPlan,
    root: &Path,
    branch: &str,
    target: &Path,
) -> Result<CreatedWorktree, String> {
    created?;
    let mut warnings = plan.warnings;
    if let Some(patterns) = &plan.sparse_patterns
        && let Err(error) = apply_sparse_checkout(
            target,
            patterns,
            &plan.checkout_workers,
            &plan.checkout_threshold,
        )
    {
        rollback_worktree(root, branch, target);
        return Err(format!("could not apply the sparse checkout: {error}"));
    }
    warnings.extend(initialize_submodules(
        target,
        plan.submodules,
        plan.sparse_patterns.is_some(),
    ));
    Ok(CreatedWorktree { warnings })
}

fn checkout_plan(root: &Path, commit: &str) -> Result<CheckoutPlan, String> {
    let Some(config) = read_git_blob(root, commit, ".hyperlattice.toml")? else {
        return Ok(CheckoutPlan::default());
    };
    let mut plan = CheckoutPlan::default();
    let Ok(text) = String::from_utf8(config) else {
        plan.warnings
            .push(".hyperlattice.toml is not UTF-8; using the default worktree checkout".into());
        return Ok(plan);
    };
    let Ok(table) = text.parse::<toml::Table>() else {
        plan.warnings
            .push(".hyperlattice.toml is invalid; using the default worktree checkout".into());
        return Ok(plan);
    };
    let Some(worktree) = table.get("worktree").and_then(|value| value.as_table()) else {
        return Ok(plan);
    };
    if let Some(value) = worktree.get("submodules") {
        match value.as_str() {
            Some("recursive") => plan.submodules = SubmoduleMode::Recursive,
            Some("top-level") => plan.submodules = SubmoduleMode::TopLevel,
            Some("none") => plan.submodules = SubmoduleMode::None,
            _ => push_warning(
                &mut plan,
                "unknown worktree submodule mode in .hyperlattice.toml; leaving submodules uninitialized",
            ),
        }
    }
    if let Some(value) = worktree.get("sparse_patterns_path") {
        match value.as_str() {
            Some(path) => {
                let path = path.trim_start_matches("./");
                if path.is_empty()
                    || path.starts_with('/')
                    || path.split('/').any(|part| part == "..")
                {
                    return Err(format!(
                        ".hyperlattice.toml names an invalid sparse-checkout pattern path: {path}"
                    ));
                }
                let patterns = read_git_blob(root, commit, path)?.ok_or_else(|| {
                    format!(
                        ".hyperlattice.toml names the sparse-checkout pattern file \"{path}\", which is not a file in {commit}"
                    )
                })?;
                plan.sparse_patterns = Some(patterns);
            }
            None => push_warning(
                &mut plan,
                "worktree sparse_patterns_path in .hyperlattice.toml is not a string; using a full checkout",
            ),
        }
    }
    Ok(plan)
}

fn push_warning(plan: &mut CheckoutPlan, text: &str) {
    plan.warnings.push(text.to_owned());
}

fn read_git_blob(root: &Path, commit: &str, path: &str) -> Result<Option<Vec<u8>>, String> {
    let object = format!("{commit}:{path}");
    let output = git_command()
        .current_dir(root)
        .args(["cat-file", "blob", &object])
        .output()
        .map_err(|error| format!("could not read {path} from {commit}: {error}"))?;
    if output.status.success() {
        Ok(Some(output.stdout))
    } else {
        Ok(None)
    }
}

fn checkout_parallel_config(root: &Path) -> (String, String) {
    let mut workers = "0".to_owned();
    let mut threshold = "250".to_owned();
    if let Some(output) = git_command()
        .current_dir(root)
        .args(["config", "--get-regexp", "^checkout[.]"])
        .output()
        .ok()
        .filter(|output| output.status.success())
    {
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            if let Some(value) = line
                .strip_prefix("checkout.workers ")
                .filter(|value| !value.is_empty())
            {
                workers = value.to_owned();
            } else if let Some(value) = line
                .strip_prefix("checkout.thresholdforparallelism ")
                .filter(|value| !value.is_empty())
            {
                threshold = value.to_owned();
            }
        }
    }
    (workers, threshold)
}

fn create_direct(
    root: &Path,
    branch: &str,
    target: &Path,
    commit: &str,
    no_checkout: bool,
    workers: &str,
    threshold: &str,
) -> Result<(), String> {
    let mut command = git_command();
    command
        .current_dir(root)
        .arg("-c")
        .arg(format!("checkout.workers={workers}"))
        .arg("-c")
        .arg(format!("checkout.thresholdForParallelism={threshold}"))
        .args(["worktree", "add"]);
    if no_checkout {
        command.arg("--no-checkout");
    }
    let output = command
        .args(["-b", branch])
        .arg(target)
        .arg(commit)
        .output();
    match output {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => Err(command_error(&output)),
        Err(error) => Err(format!("could not run git worktree: {error}")),
    }
}

fn apply_sparse_checkout(
    target: &Path,
    patterns: &[u8],
    workers: &str,
    threshold: &str,
) -> Result<(), String> {
    run_git_with_input(
        target,
        &["sparse-checkout", "set", "--no-cone", "--stdin"],
        patterns,
    )?;
    run_git(
        target,
        &[
            "-c",
            &format!("checkout.workers={workers}"),
            "-c",
            &format!("checkout.thresholdForParallelism={threshold}"),
            "checkout",
        ],
    )
}

fn initialize_submodules(target: &Path, mode: SubmoduleMode, sparse: bool) -> Vec<String> {
    if mode == SubmoduleMode::None || !git_blob_exists(target, "HEAD:.gitmodules") {
        return Vec::new();
    }
    let included = if sparse {
        match included_gitlinks(target) {
            Ok(paths) if paths.is_empty() => return Vec::new(),
            Ok(paths) => Some(paths),
            Err(error) => return vec![error],
        }
    } else {
        None
    };
    let mut command = git_command();
    command
        .current_dir(target)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["submodule", "update", "--init"]);
    if mode == SubmoduleMode::Recursive {
        command.arg("--recursive");
    }
    if let Some(paths) = included {
        command.arg("--");
        for path in paths {
            command.arg(path);
        }
    }
    match command.output() {
        Ok(output) if output.status.success() => Vec::new(),
        Ok(output) => vec![format!(
            "Submodules could not be fully checked out: {}",
            command_error(&output)
        )],
        Err(error) => vec![format!("could not initialize submodules: {error}")],
    }
}

fn included_gitlinks(target: &Path) -> Result<Vec<String>, String> {
    let stages = git_command()
        .current_dir(target)
        .args(["ls-files", "--stage", "-z"])
        .output()
        .map_err(|error| format!("could not inspect sparse worktree submodules: {error}"))?;
    if !stages.status.success() {
        return Err(format!(
            "could not inspect sparse worktree submodules: {}",
            command_error(&stages)
        ));
    }
    let mut gitlinks = std::collections::HashSet::new();
    for entry in stages
        .stdout
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
    {
        let Some(tab) = entry.iter().position(|byte| *byte == b'\t') else {
            continue;
        };
        if entry.starts_with(b"160000 ") {
            gitlinks.insert(entry[tab + 1..].to_vec());
        }
    }
    if gitlinks.is_empty() {
        return Ok(Vec::new());
    }
    let mut gitlinks: Vec<Vec<u8>> = gitlinks.into_iter().collect();
    gitlinks.sort();

    let mut probes = Vec::new();
    for path in &gitlinks {
        probes.extend_from_slice(path);
        probes.push(0);
        probes.extend_from_slice(path);
        probes.extend_from_slice(b"/\0");
    }
    if let Some(output) =
        run_git_output_with_input(target, &["sparse-checkout", "check-rules", "-z"], &probes)
    {
        let mut matched = std::collections::HashSet::new();
        for entry in output
            .stdout
            .split(|byte| *byte == 0)
            .filter(|entry| !entry.is_empty())
        {
            matched.insert(entry.to_vec());
        }
        let mut included = Vec::new();
        for path in gitlinks {
            let mut directory = path.clone();
            directory.push(b'/');
            if matched.contains(&path) || matched.contains(&directory) {
                included.push(String::from_utf8(path).map_err(|_| {
                    "non-UTF-8 submodule paths are not supported in sparse worktrees".to_owned()
                })?);
            }
        }
        return Ok(included);
    }

    let typed = git_command()
        .current_dir(target)
        .args(["ls-files", "-t", "-z"])
        .output()
        .map_err(|error| format!("could not inspect sparse-checkout paths: {error}"))?;
    if !typed.status.success() {
        return Err(format!(
            "could not inspect sparse-checkout paths: {}",
            command_error(&typed)
        ));
    }
    let mut included = Vec::new();
    for entry in typed
        .stdout
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
    {
        if entry.len() < 3 || entry[0] == b'S' || entry[1] != b' ' {
            continue;
        }
        let path = &entry[2..];
        if gitlinks.iter().any(|gitlink| gitlink == path) {
            included.push(String::from_utf8(path.to_vec()).map_err(|_| {
                "non-UTF-8 submodule paths are not supported in sparse worktrees".to_owned()
            })?);
        }
    }
    Ok(included)
}

fn git_blob_exists(root: &Path, object: &str) -> bool {
    git_command()
        .current_dir(root)
        .args(["cat-file", "-e", object])
        .output()
        .is_ok_and(|output| output.status.success())
}

fn run_git(target: &Path, args: &[&str]) -> Result<(), String> {
    let output = git_command()
        .current_dir(target)
        .args(args)
        .output()
        .map_err(|error| format!("could not run git {}: {error}", args[0]))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(command_error(&output))
    }
}

fn piped_git_output(
    target: &Path,
    args: &[&str],
    input: &[u8],
) -> Result<std::process::Output, String> {
    use std::io::{Read as _, Write as _};
    use std::process::Stdio;

    let mut child = git_command()
        .current_dir(target)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not run git {}: {error}", args[0]))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "could not open git stdin".to_owned())?;
    let input = input.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let mut stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| "could not open git stdout".to_owned())?;
    let stdout_reader = std::thread::spawn(move || {
        let mut output = Vec::new();
        stdout_pipe
            .read_to_end(&mut output)
            .map(move |_| output)
            .map_err(|error| error.to_string())
    });
    let mut stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| "could not open git stderr".to_owned())?;
    let stderr_reader = std::thread::spawn(move || {
        let mut output = Vec::new();
        stderr_pipe
            .read_to_end(&mut output)
            .map(move |_| output)
            .map_err(|error| error.to_string())
    });
    let status = child
        .wait()
        .map_err(|error| format!("could not wait for git {}: {error}", args[0]))?;
    writer
        .join()
        .map_err(|_| "git input writer panicked".to_owned())?
        .map_err(|error| format!("could not write to git {}: {error}", args[0]))?;
    let stdout = stdout_reader
        .join()
        .map_err(|_| "git stdout reader panicked".to_owned())??;
    let stderr = stderr_reader
        .join()
        .map_err(|_| "git stderr reader panicked".to_owned())??;
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

fn run_git_output_with_input(
    target: &Path,
    args: &[&str],
    input: &[u8],
) -> Option<std::process::Output> {
    let output = piped_git_output(target, args, input).ok()?;
    output.status.success().then_some(output)
}

fn run_git_with_input(target: &Path, args: &[&str], input: &[u8]) -> Result<(), String> {
    let output = piped_git_output(target, args, input)?;
    if output.status.success() {
        Ok(())
    } else {
        Err(command_error(&output))
    }
}

fn rollback_worktree(root: &Path, branch: &str, target: &Path) {
    let _ = git_command()
        .current_dir(root)
        .args(["worktree", "remove", "--force"])
        .arg(target)
        .output();
    let _ = git_command()
        .current_dir(root)
        .args(["branch", "-D", branch])
        .output();
}

fn command_error(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if stderr.is_empty() {
        format!("git exited with {}", output.status)
    } else {
        stderr
    }
}

#[cfg(target_os = "macos")]
fn git_stdout(root: &Path, args: &[&str]) -> Option<String> {
    let output = git_command().current_dir(root).args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(target_os = "macos")]
#[derive(Clone)]
struct CacheContext {
    tree: String,
    fingerprint: String,
    key: String,
    parent: PathBuf,
    bucket: PathBuf,
}

#[cfg(target_os = "macos")]
enum CacheUse {
    Exact(CacheEntry),
    Move(CacheEntry),
}

#[cfg(target_os = "macos")]
fn git_version(root: &Path) -> Option<String> {
    static VERSION: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    VERSION
        .get_or_init(|| git_stdout(root, &["version"]))
        .clone()
}

#[cfg(target_os = "macos")]
fn tracked_checkout_hooks_present(root: &Path) -> bool {
    let Some(hooks_path) = git_stdout(root, &["config", "--get", "core.hooksPath"]) else {
        return false;
    };
    if Path::new(&hooks_path).is_absolute() {
        return false;
    }
    let hooks_path = hooks_path.trim_start_matches("./").trim_end_matches('/');
    if hooks_path.is_empty() || hooks_path.split('/').any(|part| part == "..") {
        return false;
    }
    let object = format!("HEAD:{hooks_path}/post-index-change");
    git_command()
        .current_dir(root)
        .args(["cat-file", "-e", &object])
        .output()
        .is_ok_and(|output| output.status.success())
}

#[cfg(target_os = "macos")]
fn cache_context(root: &Path, commit: &str) -> Option<CacheContext> {
    let tree_spec = format!("{commit}^{{tree}}");
    let (repository, config, variables) = std::thread::scope(|scope| {
        let repository = scope.spawn(|| {
            git_stdout(
                root,
                &[
                    "rev-parse",
                    &tree_spec,
                    "--show-object-format",
                    "--path-format=absolute",
                    "--git-common-dir",
                    "--git-path",
                    "hooks/post-index-change",
                    "--git-path",
                    "info/attributes",
                ],
            )
        });
        let config = scope.spawn(|| git_stdout(root, &["config", "--show-origin", "--list"]));
        let variables = scope.spawn(|| git_stdout(root, &["var", "-l"]));
        (
            repository.join().ok().flatten(),
            config.join().ok().flatten(),
            variables.join().ok().flatten(),
        )
    });
    let repository = repository?;
    let mut repository_lines = repository.lines();
    let tree = repository_lines.next()?;
    let object_format = repository_lines.next()?;
    let common = repository_lines.next()?.to_owned();
    let post_index_hook = repository_lines.next()?;
    let repository_attributes = PathBuf::from(repository_lines.next()?);
    if object_format != "sha1"
        || Path::new(post_index_hook).exists()
        || tracked_checkout_hooks_present(root)
    {
        return None;
    }
    let version = git_version(root)?;
    let tree = tree.to_owned();
    let config = config?;
    if config.lines().any(|line| {
        let setting = line.split_once('\t').map_or(line, |(_, setting)| setting);
        let (key, value) = setting.split_once('=').unwrap_or((setting, "true"));
        key.eq_ignore_ascii_case("extensions.worktreeconfig")
            && !matches!(
                value.to_ascii_lowercase().as_str(),
                "false" | "no" | "off" | "0"
            )
    }) {
        return None;
    }

    let mut hash = Sha256::new();
    hash.update(version.as_bytes());
    hash.update([0]);
    hash.update(config.as_bytes());
    let variables = variables?;
    for variable in ["GIT_ATTR_SYSTEM", "GIT_ATTR_GLOBAL"] {
        let prefix = format!("{variable}=");
        let path = variables
            .lines()
            .find_map(|line| line.strip_prefix(&prefix))?;
        hash.update([0]);
        hash.update(path.as_bytes());
        if !path.is_empty()
            && let Ok(contents) = std::fs::read(path)
        {
            hash.update(contents.len().to_be_bytes());
            hash.update(contents);
        }
    }
    if let Ok(contents) = std::fs::read(repository_attributes) {
        hash.update(contents.len().to_be_bytes());
        hash.update(contents);
    }
    let fingerprint = hex(&hash.finalize()[..8]);
    let key = format!("{tree}-{fingerprint}");
    let parent = PathBuf::from(common).join("hl-checkout-cache-v2");
    cleanup_interrupted_cache_work(&parent);
    let bucket = parent.join(&key);
    let context = CacheContext {
        tree,
        fingerprint,
        key,
        parent,
        bucket,
    };
    if filter_marker(&context).is_file() {
        return None;
    }
    Some(context)
}

#[cfg(target_os = "macos")]
fn lookup_cache(root: &Path, context: &CacheContext) -> Option<CacheUse> {
    let files = context.bucket.join("files");
    let index = context.bucket.join("index");
    if files.is_dir() && index.is_file() {
        prune_caches(&context.parent, &context.key);
        return Some(CacheUse::Exact(CacheEntry {
            tree: context.tree.clone(),
            files,
            index,
            modified: None,
        }));
    }
    select_base(root, &context.parent, &context.fingerprint, &context.tree).map(CacheUse::Move)
}

#[cfg(target_os = "macos")]
fn filter_marker(context: &CacheContext) -> PathBuf {
    context.parent.join(format!(".no-cache-{}", context.key))
}

#[cfg(target_os = "macos")]
fn uses_filter_for_tree(root: &Path, context: &CacheContext) -> Option<bool> {
    let index = context.parent.join(format!(
        ".attributes-{}-{}",
        std::process::id(),
        context.key
    ));
    let _ = std::fs::remove_file(&index);
    let read = cache_git_command(root)
        .args(["read-tree", &context.tree])
        .env("GIT_INDEX_FILE", &index)
        .output()
        .ok()?;
    if !read.status.success() {
        let _ = std::fs::remove_file(&index);
        return None;
    }
    let result = uses_filter(root, &index);
    let _ = std::fs::remove_file(&index);
    result
}

#[cfg(target_os = "macos")]
thread_local! {
    static LOW_PRIORITY_CACHE_BUILD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(target_os = "macos")]
struct CacheBuildPriority;

#[cfg(target_os = "macos")]
impl CacheBuildPriority {
    fn enter() -> Self {
        LOW_PRIORITY_CACHE_BUILD.with(|low_priority| low_priority.set(true));
        Self
    }
}

#[cfg(target_os = "macos")]
impl Drop for CacheBuildPriority {
    fn drop(&mut self) {
        LOW_PRIORITY_CACHE_BUILD.with(|low_priority| low_priority.set(false));
    }
}

#[cfg(target_os = "macos")]
fn cache_build_git_command() -> std::process::Command {
    if LOW_PRIORITY_CACHE_BUILD.with(|low_priority| low_priority.get()) {
        crate::process::low_priority_git_command()
    } else {
        git_command()
    }
}

#[cfg(target_os = "macos")]
fn snapshot_clean_checkout(root: &Path, context: &CacheContext, checkout: &Path) -> Option<()> {
    static BUILD_LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    let _build_guard = BUILD_LOCK
        .get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let files = context.bucket.join("files");
    let index = context.bucket.join("index");
    if files.is_dir() && index.is_file() {
        return Some(());
    }
    std::fs::create_dir_all(&context.parent).ok()?;
    match uses_filter_for_tree(root, context) {
        Some(false) => {}
        Some(true) => {
            let _ = std::fs::write(filter_marker(context), []);
            return None;
        }
        None => return None,
    }
    let unique = format!("{}-{}-snapshot", context.key, std::process::id());
    let staging = context.parent.join(format!(".tmp-{unique}"));
    let staging_files = staging.join("files");
    let staging_index = staging.join("index");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).ok()?;
    let result = (|| {
        clone_directory(checkout, &staging_files).ok()?;
        std::fs::remove_file(staging_files.join(".git")).ok()?;
        let source_index = worktree_index(checkout)?;
        restat_index_file(&source_index, &staging_index, &staging_files, false)?;
        Some(())
    })();
    if result.is_none() {
        let _ = std::fs::remove_dir_all(&staging);
        return None;
    }
    if std::fs::rename(&staging, &context.bucket).is_err() {
        let _ = std::fs::remove_dir_all(&staging);
        if !files.is_dir() || !index.is_file() {
            return None;
        }
    }
    prune_caches(&context.parent, &context.key);
    Some(())
}

#[cfg(target_os = "macos")]
fn build_cache(root: &Path, context: &CacheContext) -> Option<()> {
    static BUILD_LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    let _priority = CacheBuildPriority::enter();
    let _build_guard = BUILD_LOCK
        .get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let files = context.bucket.join("files");
    let index = context.bucket.join("index");
    if files.is_dir() && index.is_file() {
        return Some(());
    }

    std::fs::create_dir_all(&context.parent).ok()?;
    match uses_filter_for_tree(root, context) {
        Some(false) => {}
        Some(true) => {
            let _ = std::fs::write(filter_marker(context), []);
            return None;
        }
        None => return None,
    }
    static NEXT_STAGING: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let unique = format!(
        "{}-{}-{}",
        context.key,
        std::process::id(),
        NEXT_STAGING.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let staging = context.parent.join(format!(".tmp-{unique}"));
    let staging_files = staging.join("files");
    let staging_index = staging.join("index");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).ok()?;

    let base = select_base(root, &context.parent, &context.fingerprint, &context.tree);
    if !populate_staging(
        root,
        &context.tree,
        &staging,
        &staging_files,
        &staging_index,
        base.as_ref(),
    ) {
        let _ = std::fs::remove_dir_all(&staging);
        return None;
    }
    if std::fs::rename(&staging, &context.bucket).is_err() {
        let _ = std::fs::remove_dir_all(&staging);
        if !files.is_dir() || !index.is_file() {
            return None;
        }
    }
    prune_caches(&context.parent, &context.key);
    Some(())
}

#[cfg(target_os = "macos")]
#[derive(Default)]
struct CacheTasks {
    pending: std::collections::HashSet<String>,
    active: usize,
}

#[cfg(target_os = "macos")]
fn cache_tasks() -> &'static (std::sync::Mutex<CacheTasks>, std::sync::Condvar) {
    static TASKS: std::sync::OnceLock<(std::sync::Mutex<CacheTasks>, std::sync::Condvar)> =
        std::sync::OnceLock::new();
    TASKS.get_or_init(|| (std::sync::Mutex::default(), std::sync::Condvar::new()))
}

#[cfg(target_os = "macos")]
fn spawn_cache_task(name: &str, task: impl FnOnce() + Send + 'static) -> bool {
    let (tasks, _) = cache_tasks();
    if let Ok(mut tasks) = tasks.lock() {
        tasks.active += 1;
    } else {
        return false;
    }
    let spawn = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(task));
            if let Ok(mut tasks) = cache_tasks().0.lock() {
                tasks.active -= 1;
            }
            cache_tasks().1.notify_all();
            if let Err(payload) = result {
                std::panic::resume_unwind(payload);
            }
        });
    if spawn.is_err()
        && let Ok(mut tasks) = cache_tasks().0.lock()
    {
        tasks.active -= 1;
        cache_tasks().1.notify_all();
    }
    spawn.is_ok()
}

#[cfg(target_os = "macos")]
fn schedule_cache_build(root: &Path, context: &CacheContext) {
    let key = format!("{}:{}", context.bucket.display(), context.key);
    let root = root.to_owned();
    let context = context.clone();
    {
        let Ok(mut tasks) = cache_tasks().0.lock() else {
            return;
        };
        if !tasks.pending.insert(key.clone()) {
            return;
        }
    }
    let pending_key = key.clone();
    if !spawn_cache_task("hyperlattice-worktree-cache", move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = build_cache(&root, &context);
        }));
        if let Ok(mut tasks) = cache_tasks().0.lock() {
            tasks.pending.remove(&pending_key);
        }
        if let Err(payload) = result {
            std::panic::resume_unwind(payload);
        }
    }) && let Ok(mut tasks) = cache_tasks().0.lock()
    {
        tasks.pending.remove(&key);
    }
}

#[cfg(target_os = "macos")]
pub fn drain_cache_tasks() {
    let (tasks, finished) = cache_tasks();
    let Ok(mut tasks) = tasks.lock() else {
        return;
    };
    while tasks.active > 0 {
        let Ok(waited) = finished.wait(tasks) else {
            return;
        };
        tasks = waited;
    }
}

#[cfg(not(target_os = "macos"))]
pub fn drain_cache_tasks() {}

#[cfg(target_os = "macos")]
struct CacheEntry {
    tree: String,
    files: PathBuf,
    index: PathBuf,
    modified: Option<std::time::SystemTime>,
}

#[cfg(target_os = "macos")]
struct TreeChanges {
    count: usize,
    attributes: bool,
    added: Vec<Vec<u8>>,
}

#[cfg(target_os = "macos")]
fn git_bytes(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = cache_build_git_command()
        .current_dir(root)
        .args(args)
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

#[cfg(target_os = "macos")]
fn cache_entries(parent: &Path, fingerprint: &str) -> Vec<CacheEntry> {
    let mut entries: Vec<_> = std::fs::read_dir(parent)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(std::result::Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let (tree, entry_fingerprint) = name.split_once('-')?;
            if tree.len() != 40
                || !tree.bytes().all(|byte| byte.is_ascii_hexdigit())
                || entry_fingerprint != fingerprint
            {
                return None;
            }
            let directory = entry.path();
            let files = directory.join("files");
            let index = directory.join("index");
            (files.is_dir() && index.is_file()).then(|| CacheEntry {
                tree: tree.to_owned(),
                files,
                index,
                modified: entry
                    .metadata()
                    .and_then(|metadata| metadata.modified())
                    .ok(),
            })
        })
        .collect();
    entries.sort_by_key(|entry| entry.modified);
    entries.reverse();
    entries
}

#[cfg(target_os = "macos")]
fn changed_paths(root: &Path, from: &str, to: &str) -> Option<TreeChanges> {
    let output = git_bytes(
        root,
        &[
            "diff-tree",
            "-r",
            "-z",
            "--no-renames",
            "--name-status",
            from,
            to,
        ],
    )?;
    let fields: Vec<_> = output.split(|byte| *byte == 0).collect();
    let mut changes = TreeChanges {
        count: 0,
        attributes: false,
        added: Vec::new(),
    };
    let mut index = 0;
    while index + 1 < fields.len() {
        let status = fields[index];
        let path = fields[index + 1];
        if status.is_empty() {
            break;
        }
        changes.count += 1;
        if path == b".gitattributes" || path.ends_with(b"/.gitattributes") {
            changes.attributes = true;
        }
        if status.first() == Some(&b'A') {
            changes.added.push(path.to_vec());
        }
        index += 2;
    }
    Some(changes)
}

#[cfg(target_os = "macos")]
fn folded_path(bytes: &[u8]) -> String {
    use unicode_normalization::UnicodeNormalization as _;
    String::from_utf8_lossy(bytes)
        .nfc()
        .collect::<String>()
        .to_lowercase()
}

#[cfg(target_os = "macos")]
fn path_prefixes(path: &[u8]) -> Vec<&[u8]> {
    let mut prefixes: Vec<_> = path
        .iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'/')
        .map(|(index, _)| &path[..index])
        .filter(|prefix| !prefix.is_empty())
        .collect();
    prefixes.push(path);
    prefixes
}

#[cfg(target_os = "macos")]
fn case_safe_reuse(root: &Path, index: &Path, changes: &TreeChanges) -> bool {
    use std::collections::HashMap;
    if changes.added.is_empty() {
        return true;
    }
    let Some(files) = git_index_output(root, index, &["ls-files", "-z"]) else {
        return false;
    };
    let mut spellings: HashMap<String, Vec<u8>> = HashMap::new();
    for file in files
        .split(|byte| *byte == 0)
        .filter(|file| !file.is_empty())
    {
        for prefix in path_prefixes(file) {
            spellings
                .entry(folded_path(prefix))
                .or_insert_with(|| prefix.to_vec());
        }
    }
    for added in &changes.added {
        let prefixes = path_prefixes(added);
        for (position, prefix) in prefixes.iter().enumerate() {
            let is_file = position + 1 == prefixes.len();
            if let Some(existing) = spellings.get(&folded_path(prefix))
                && (existing.as_slice() != *prefix || is_file)
            {
                return false;
            }
        }
    }
    true
}

#[cfg(target_os = "macos")]
fn select_base(
    root: &Path,
    parent: &Path,
    fingerprint: &str,
    target_tree: &str,
) -> Option<CacheEntry> {
    const REBUILD_AFTER_CHANGED_FILES: usize = 500;
    for entry in cache_entries(parent, fingerprint) {
        if entry.tree == target_tree {
            continue;
        }
        let Some(changes) = changed_paths(root, &entry.tree, target_tree) else {
            continue;
        };
        if changes.count <= REBUILD_AFTER_CHANGED_FILES
            && !changes.attributes
            && case_safe_reuse(root, &entry.index, &changes)
        {
            return Some(entry);
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn cache_git_command(root: &Path) -> std::process::Command {
    let mut command = cache_build_git_command();
    command.current_dir(root);
    for setting in [
        "index.version=2",
        "index.skipHash=false",
        "core.splitIndex=false",
        "core.untrackedCache=false",
        "core.fsmonitor=false",
        "core.sparseCheckout=false",
        "core.hooksPath=/dev/null",
        "checkout.workers=1",
        "submodule.recurse=false",
    ] {
        command.arg("-c").arg(setting);
    }
    command
}

#[cfg(target_os = "macos")]
fn read_tree(root: &Path, index: &Path, files: &Path, args: &[&str]) -> Option<()> {
    cache_git_command(root)
        .args(args)
        .env("GIT_INDEX_FILE", index)
        .env("GIT_WORK_TREE", files)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|_| restat_index_file(index, index, files, false))
}

#[cfg(target_os = "macos")]
fn clone_directory(source: &Path, target: &Path) -> std::io::Result<()> {
    let parent = target.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    let name = target.file_name().ok_or(std::io::ErrorKind::InvalidInput)?;
    let source = std::fs::File::open(source)?;
    let destination_parent = std::fs::File::open(parent)?;
    rustix::fs::fclonefileat(
        &source,
        &destination_parent,
        name,
        rustix::fs::CloneFlags::NOFOLLOW,
    )
    .map_err(std::io::Error::from)
}

#[cfg(target_os = "macos")]
fn populate_full(
    root: &Path,
    tree: &str,
    staging: &Path,
    files: &Path,
    index: &Path,
) -> Option<()> {
    let _ = std::fs::remove_dir_all(staging);
    std::fs::create_dir_all(files).ok()?;
    read_tree(root, index, files, &["read-tree", "--reset", "-u", tree])
}

#[cfg(target_os = "macos")]
fn populate_moved(
    root: &Path,
    tree: &str,
    staging: &Path,
    files: &Path,
    index: &Path,
    base: &CacheEntry,
) -> Option<()> {
    let _ = std::fs::remove_dir_all(staging);
    std::fs::create_dir_all(staging).ok()?;
    clone_directory(&base.files, files).ok()?;
    restat_index_file(&base.index, index, files, true)?;
    read_tree(
        root,
        index,
        files,
        &["read-tree", "-m", "-u", &base.tree, tree],
    )
}

#[cfg(target_os = "macos")]
fn populate_staging(
    root: &Path,
    tree: &str,
    staging: &Path,
    files: &Path,
    index: &Path,
    base: Option<&CacheEntry>,
) -> bool {
    if let Some(base) = base
        && populate_moved(root, tree, staging, files, index, base).is_some()
    {
        return true;
    }
    populate_full(root, tree, staging, files, index).is_some()
}

#[cfg(target_os = "macos")]
fn git_index_output(root: &Path, index: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = cache_build_git_command()
        .current_dir(root)
        .args(args)
        .env("GIT_INDEX_FILE", index)
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

#[cfg(target_os = "macos")]
fn git_index_input_output(
    root: &Path,
    index: &Path,
    args: &[&str],
    input: Vec<u8>,
) -> Option<Vec<u8>> {
    use std::io::Write as _;
    let mut child = cache_build_git_command()
        .current_dir(root)
        .args(args)
        .env("GIT_INDEX_FILE", index)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let writer = std::thread::spawn(move || stdin.write_all(&input).ok());
    let output = child.wait_with_output().ok()?;
    writer.join().ok()??;
    output.status.success().then_some(output.stdout)
}

#[cfg(target_os = "macos")]
fn uses_filter(root: &Path, index: &Path) -> Option<bool> {
    let files = git_index_output(root, index, &["ls-files", "-z"])?;
    let output = git_index_input_output(
        root,
        index,
        &["check-attr", "--cached", "--all", "-z", "--stdin"],
        files,
    )?;
    let fields: Vec<_> = output.split(|byte| *byte == 0).collect();
    Some(
        fields
            .as_chunks::<3>()
            .0
            .iter()
            .any(|field| field[1] == b"filter"),
    )
}

#[cfg(target_os = "macos")]
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(target_os = "macos")]
fn interrupted_owner(name: &str) -> Option<u32> {
    if name.starts_with(".tmp-") {
        let mut parts = name.rsplit('-');
        parts.next()?;
        parts.next()?.parse().ok()
    } else if let Some(rest) = name.strip_prefix(".attributes-") {
        rest.split('-').next()?.parse().ok()
    } else if name.starts_with(".trash-") {
        name.rsplit('-').next()?.parse().ok()
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn process_running(process_id: u32) -> Option<bool> {
    std::process::Command::new("/bin/ps")
        .args(["-p", &process_id.to_string(), "-o", "pid="])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .ok()
        .map(|status| status.success())
}

#[cfg(target_os = "macos")]
fn cleanup_interrupted_cache_work(parent: &Path) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.filter_map(std::result::Result::ok) {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(owner) = interrupted_owner(&name) else {
            continue;
        };
        if process_running(owner).unwrap_or(true) {
            continue;
        }
        if entry.file_type().is_ok_and(|kind| kind.is_file()) {
            let _ = std::fs::remove_file(entry.path());
            continue;
        }
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let trash = parent.join(format!(
            ".trash-interrupted-{}-{}",
            name,
            std::process::id()
        ));
        if std::fs::rename(entry.path(), &trash).is_ok() {
            spawn_cache_task("hyperlattice-worktree-cache-cleanup", move || {
                let _ = std::fs::remove_dir_all(trash);
            });
        }
    }
}

#[cfg(target_os = "macos")]
fn prune_caches(parent: &Path, current: &str) {
    const KEEP: usize = 3;
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    let mut caches: Vec<_> = entries
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            !name.starts_with(".tmp-") && !name.starts_with(".trash-")
        })
        .collect();
    caches.sort_by_key(|entry| {
        entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
    });
    let remove_count = caches.len().saturating_sub(KEEP);
    for entry in caches.into_iter().take(remove_count) {
        if entry.file_name().to_string_lossy() == current {
            continue;
        }
        let trash = parent.join(format!(
            ".trash-{}-{}",
            entry.file_name().to_string_lossy(),
            std::process::id()
        ));
        if std::fs::rename(entry.path(), &trash).is_ok() {
            spawn_cache_task("hyperlattice-worktree-cache-cleanup", move || {
                let _ = std::fs::remove_dir_all(trash);
            });
        }
    }
}

#[cfg(target_os = "macos")]
fn cache_entry_directory(cache: &CacheEntry) -> Option<PathBuf> {
    cache.files.parent().map(Path::to_owned)
}

#[cfg(target_os = "macos")]
fn discard_cache_entry(cache: &CacheEntry) {
    let Some(directory) = cache_entry_directory(cache) else {
        return;
    };
    let Some(parent) = directory.parent() else {
        return;
    };
    let Some(name) = directory.file_name() else {
        return;
    };
    let trash = parent.join(format!(
        ".trash-{}-{}",
        name.to_string_lossy(),
        std::process::id()
    ));
    if std::fs::rename(&directory, &trash).is_ok() {
        spawn_cache_task("hyperlattice-worktree-cache-cleanup", move || {
            let _ = std::fs::remove_dir_all(trash);
        });
    }
}

#[cfg(target_os = "macos")]
fn recover_cached_creation(
    root: &Path,
    branch: &str,
    target: &Path,
    commit: &str,
    context: &CacheContext,
) -> Result<(), String> {
    rollback_worktree(root, branch, target);
    let (workers, threshold) = checkout_parallel_config(root);
    let created = create_direct(root, branch, target, commit, false, &workers, &threshold);
    if created.is_ok() {
        schedule_cache_build(root, context);
    }
    created
}

#[cfg(target_os = "macos")]
fn checkout_hook_paths(root: &Path) -> Option<(PathBuf, PathBuf)> {
    let output = git_stdout(
        root,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "hooks/post-index-change",
            "--git-path",
            "hooks/post-checkout",
        ],
    )?;
    let mut lines = output.lines();
    Some((PathBuf::from(lines.next()?), PathBuf::from(lines.next()?)))
}

#[cfg(target_os = "macos")]
fn run_post_checkout_hook(target: &Path, hook: &Path) -> Result<(), String> {
    if !hook.exists() {
        return Ok(());
    }
    let Some(commit) = git_stdout(target, &["rev-parse", "HEAD"]) else {
        return Err("could not resolve the worktree commit".into());
    };
    let output = git_command()
        .current_dir(target)
        .args([
            "hook",
            "run",
            "--ignore-missing",
            "post-checkout",
            "--",
            "0000000000000000000000000000000000000000",
            &commit,
            "1",
        ])
        .output()
        .map_err(|error| format!("could not run the post-checkout hook: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(command_error(&output))
    }
}

#[cfg(target_os = "macos")]
fn move_checkout(target: &Path, index: &Path, from: &str, to: &str) -> bool {
    cache_git_command(target)
        .args(["read-tree", "-m", "-u", from, to])
        .output()
        .is_ok_and(|output| output.status.success())
        && restat_index_file(index, index, target, false).is_some()
}

#[cfg(target_os = "macos")]
fn create_cached(
    root: &Path,
    branch: &str,
    target: &Path,
    commit: &str,
    context: &CacheContext,
    cache: &CacheUse,
) -> Result<(), String> {
    let output = git_command()
        .current_dir(root)
        .args(["worktree", "add", "--no-checkout", "-b", branch])
        .arg(target)
        .arg(commit)
        .output()
        .map_err(|error| format!("could not run git worktree: {error}"))?;
    if !output.status.success() {
        return Err(command_error(&output));
    }

    let (base, moving) = match cache {
        CacheUse::Exact(entry) => (entry, false),
        CacheUse::Move(entry) => (entry, true),
    };
    if clone_checkout(&base.files, target).is_err() {
        return recover_cached_creation(root, branch, target, commit, context);
    }

    let Some(index) = worktree_index(target) else {
        return recover_cached_creation(root, branch, target, commit, context);
    };
    if restat_index_file(&base.index, &index, target, true).is_none() {
        discard_cache_entry(base);
        return recover_cached_creation(root, branch, target, commit, context);
    }
    if moving && !move_checkout(target, &index, &base.tree, &context.tree) {
        return recover_cached_creation(root, branch, target, commit, context);
    }
    let (post_index_hook, post_checkout_hook) = checkout_hook_paths(target)
        .ok_or_else(|| "could not resolve worktree hook paths".to_owned())?;
    if post_index_hook.exists() {
        discard_cache_entry(base);
        return recover_cached_creation(root, branch, target, commit, context);
    }
    run_post_checkout_hook(target, &post_checkout_hook)?;
    if moving {
        schedule_cache_build(root, context);
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn worktree_index(target: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(target.join(".git")).ok()?;
    let gitdir = text.trim().strip_prefix("gitdir: ")?;
    let path = PathBuf::from(gitdir);
    let path = if path.is_absolute() {
        path
    } else {
        target.join(path)
    };
    Some(path.join("index"))
}

#[cfg(target_os = "macos")]
fn clone_checkout(cache: &Path, target: &Path) -> Result<(), String> {
    let parent = target
        .parent()
        .ok_or_else(|| "worktree target has no parent directory".to_owned())?;
    let name = target
        .file_name()
        .ok_or_else(|| "worktree target has no directory name".to_owned())?;
    let mut clone_name = OsString::from(".");
    clone_name.push(name);
    clone_name.push(format!(".hl-clone-{}", std::process::id()));
    let clone = parent.join(&clone_name);
    let _ = std::fs::remove_dir_all(&clone);

    let clone_result = std::fs::File::open(cache)
        .and_then(|source| {
            std::fs::File::open(parent).map(|destination_parent| (source, destination_parent))
        })
        .and_then(|(source, destination_parent)| {
            rustix::fs::fclonefileat(
                &source,
                &destination_parent,
                &clone_name,
                rustix::fs::CloneFlags::NOFOLLOW,
            )
            .map_err(std::io::Error::from)
        });
    if let Err(error) = clone_result {
        let _ = std::fs::remove_dir_all(&clone);
        return Err(format!("could not clone the cached checkout: {error}"));
    }

    let original_git = target.join(".git");
    let cloned_git = clone.join(".git");
    if let Err(error) = std::fs::rename(&original_git, &cloned_git) {
        let _ = std::fs::remove_dir_all(&clone);
        return Err(format!("could not move worktree git metadata: {error}"));
    }
    if let Err(error) = std::fs::remove_dir(target) {
        let _ = std::fs::rename(&cloned_git, &original_git);
        let _ = std::fs::remove_dir_all(&clone);
        return Err(format!(
            "could not clear the new worktree directory: {error}"
        ));
    }
    if let Err(error) = std::fs::rename(&clone, target) {
        let _ = std::fs::create_dir(target);
        let _ = std::fs::rename(&cloned_git, &original_git);
        let _ = std::fs::remove_dir_all(&clone);
        return Err(format!(
            "could not move the cloned checkout into place: {error}"
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
mod index {
    use sha1::{Digest as _, Sha1};
    use std::collections::HashSet;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::MetadataExt as _;
    use std::path::{Path, PathBuf};

    const ENTRY_FIXED_BYTES: usize = 62;
    const SHA1_BYTES: usize = 20;
    const MODE_TYPE_MASK: u32 = 0o170000;
    const MODE_REGULAR: u32 = 0o100000;
    const MODE_SYMLINK: u32 = 0o120000;
    const MODE_DIRECTORY: u32 = 0o040000;
    const MODE_GITLINK: u32 = 0o160000;
    const FLAG_ASSUME_VALID: u16 = 0x8000;
    const FLAG_EXTENDED: u16 = 0x4000;
    const FLAG_STAGE: u16 = 0x3000;
    const FLAG_NAME_LENGTH: u16 = 0x0fff;
    const EXTENDED_SKIP_WORKTREE: u16 = 0x4000;

    struct ParsedIndex {
        bytes: Vec<u8>,
        entries: Vec<(usize, Vec<u8>)>,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Kind {
        File,
        Executable,
        Symlink,
        Directory,
        Other,
    }

    struct EntryStat {
        ctime_seconds: u32,
        ctime_nanoseconds: u32,
        mtime_seconds: u32,
        mtime_nanoseconds: u32,
        dev: u32,
        ino: u32,
        uid: u32,
        gid: u32,
        size: u32,
        kind: Kind,
    }

    fn u16_at(bytes: &[u8], offset: usize) -> u16 {
        u16::from_be_bytes([bytes[offset], bytes[offset + 1]])
    }

    fn u32_at(bytes: &[u8], offset: usize) -> u32 {
        u32::from_be_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ])
    }

    fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
    }

    fn parse(bytes: Vec<u8>) -> Option<ParsedIndex> {
        if bytes.len() < 12 + SHA1_BYTES || bytes[..4] != *b"DIRC" {
            return None;
        }
        let version = u32_at(&bytes, 4);
        if version != 2 && version != 3 {
            return None;
        }
        let checksum = Sha1::digest(&bytes[..bytes.len() - SHA1_BYTES]);
        if checksum.as_slice() != &bytes[bytes.len() - SHA1_BYTES..] {
            return None;
        }
        let count = u32_at(&bytes, 8) as usize;
        if count > (bytes.len() - 12 - SHA1_BYTES) / ENTRY_FIXED_BYTES {
            return None;
        }
        let mut entries = Vec::with_capacity(count);
        let mut offset = 12usize;
        for _ in 0..count {
            if offset + ENTRY_FIXED_BYTES > bytes.len() - SHA1_BYTES {
                return None;
            }
            let flags = u16_at(&bytes, offset + 60);
            if flags & (FLAG_ASSUME_VALID | FLAG_STAGE) != 0 {
                return None;
            }
            let mut name_start = offset + ENTRY_FIXED_BYTES;
            if flags & FLAG_EXTENDED != 0 {
                if version < 3
                    || name_start + 2 > bytes.len() - SHA1_BYTES
                    || u16_at(&bytes, name_start) & EXTENDED_SKIP_WORKTREE != 0
                {
                    return None;
                }
                name_start += 2;
            }
            let name_length = usize::from(flags & FLAG_NAME_LENGTH);
            let name_end = if name_length < usize::from(FLAG_NAME_LENGTH) {
                let end = name_start.checked_add(name_length)?;
                if bytes.get(end) != Some(&0) {
                    return None;
                }
                end
            } else {
                bytes[name_start..]
                    .iter()
                    .position(|byte| *byte == 0)
                    .map(|position| name_start + position)?
            };
            entries.push((offset, bytes[name_start..name_end].to_vec()));
            offset += (name_end - offset + 8) & !7;
        }
        while offset < bytes.len() - SHA1_BYTES {
            if offset + 8 > bytes.len() - SHA1_BYTES {
                return None;
            }
            if matches!(
                &bytes[offset..offset + 4],
                b"link" | b"FSMN" | b"sdir" | b"UNTR"
            ) {
                return None;
            }
            let length = u32_at(&bytes, offset + 4) as usize;
            offset = offset.checked_add(8)?.checked_add(length)?;
        }
        (offset == bytes.len() - SHA1_BYTES).then_some(ParsedIndex { bytes, entries })
    }

    fn index_kind(mode: u32) -> Kind {
        match mode & MODE_TYPE_MASK {
            MODE_REGULAR if mode & 0o111 != 0 => Kind::Executable,
            MODE_REGULAR => Kind::File,
            MODE_SYMLINK => Kind::Symlink,
            MODE_GITLINK => Kind::Directory,
            _ => Kind::Other,
        }
    }

    fn stat(path: &Path) -> Option<EntryStat> {
        let metadata = std::fs::symlink_metadata(path).ok()?;
        let mode = metadata.mode();
        let kind = match mode & MODE_TYPE_MASK {
            MODE_REGULAR if mode & 0o111 != 0 => Kind::Executable,
            MODE_REGULAR => Kind::File,
            MODE_SYMLINK => Kind::Symlink,
            MODE_DIRECTORY => Kind::Directory,
            _ => Kind::Other,
        };
        Some(EntryStat {
            ctime_seconds: metadata.ctime() as u32,
            ctime_nanoseconds: metadata.ctime_nsec() as u32,
            mtime_seconds: metadata.mtime() as u32,
            mtime_nanoseconds: metadata.mtime_nsec() as u32,
            dev: metadata.dev() as u32,
            ino: metadata.ino() as u32,
            uid: metadata.uid(),
            gid: metadata.gid(),
            size: metadata.size() as u32,
            kind,
        })
    }

    fn restat(parsed: ParsedIndex, root: &Path, verify: bool) -> Option<Vec<u8>> {
        use rayon::prelude::*;

        let mut bytes = parsed.bytes;
        let entries: Option<Vec<_>> = parsed
            .entries
            .into_par_iter()
            .map(|(entry_offset, entry_path)| {
                let path = root.join(PathBuf::from(OsStr::from_bytes(&entry_path)));
                let kind = index_kind(u32_at(&bytes, entry_offset + 24));
                let Some(stat) = stat(&path) else {
                    return (kind == Kind::Directory).then_some((entry_offset, None, kind));
                };
                if stat.kind != kind {
                    return None;
                }
                if verify
                    && kind != Kind::Directory
                    && (u32_at(&bytes, entry_offset + 8) != stat.mtime_seconds
                        || u32_at(&bytes, entry_offset + 12) != stat.mtime_nanoseconds
                        || u32_at(&bytes, entry_offset + 36) != stat.size)
                {
                    return None;
                }
                Some((entry_offset, Some(stat), kind))
            })
            .collect();
        let mut files = HashSet::new();
        for (entry_offset, stat, kind) in entries? {
            let Some(stat) = stat else {
                continue;
            };
            if kind != Kind::Directory && !files.insert((stat.dev, stat.ino)) {
                return None;
            }
            write_u32(&mut bytes, entry_offset, stat.ctime_seconds);
            write_u32(&mut bytes, entry_offset + 4, stat.ctime_nanoseconds);
            write_u32(&mut bytes, entry_offset + 8, stat.mtime_seconds);
            write_u32(&mut bytes, entry_offset + 12, stat.mtime_nanoseconds);
            write_u32(&mut bytes, entry_offset + 16, stat.dev);
            write_u32(&mut bytes, entry_offset + 20, stat.ino);
            write_u32(&mut bytes, entry_offset + 28, stat.uid);
            write_u32(&mut bytes, entry_offset + 32, stat.gid);
            write_u32(&mut bytes, entry_offset + 36, stat.size);
        }
        let checksum_offset = bytes.len() - SHA1_BYTES;
        let checksum = Sha1::digest(&bytes[..checksum_offset]);
        bytes[checksum_offset..].copy_from_slice(&checksum);
        Some(bytes)
    }

    pub fn restat_file(source: &Path, target: &Path, root: &Path, verify: bool) -> Option<()> {
        let parsed = parse(std::fs::read(source).ok()?)?;
        let bytes = restat(parsed, root, verify)?;
        let temporary = target.with_file_name(format!("index.tmp-{}", std::process::id()));
        std::fs::write(&temporary, bytes).ok()?;
        let result = std::fs::rename(&temporary, target);
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result.ok()
    }
}

#[cfg(target_os = "macos")]
fn restat_index_file(source: &Path, target: &Path, root: &Path, verify: bool) -> Option<()> {
    index::restat_file(source, target, root, verify)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::{create, drain_cache_tasks};
    use std::path::{Path, PathBuf};
    use std::process::Command;

    fn git(root: &Path, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn init_repository(root: &Path) {
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("README.md"), "cached checkout\n").unwrap();
        std::fs::write(root.join("src/café.txt"), "unicode contents\n").unwrap();
        git(root, &["init", "-q"]);
        git(root, &["add", "README.md", "src/café.txt"]);
        git(
            root,
            &[
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=test",
                "commit",
                "-qm",
                "initial",
            ],
        );
    }

    fn assert_clean_worktree(path: &Path, branch: &str) {
        assert_eq!(
            std::fs::read_to_string(path.join("src/café.txt")).unwrap(),
            "unicode contents\n"
        );
        let output = Command::new("git")
            .current_dir(path)
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), branch);
        let output = Command::new("git")
            .current_dir(path)
            .args(["status", "--short"])
            .output()
            .unwrap();
        assert!(
            output.status.success() && output.stdout.is_empty(),
            "status: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }

    #[test]
    fn filtered_checkouts_fall_back_to_plain_git() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join(".gitattributes"), "*.txt filter=testfilter\n").unwrap();
        std::fs::write(root.join("file.txt"), "contents\n").unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/café.txt"), "unicode contents\n").unwrap();
        git(&root, &["init", "-q"]);
        git(
            &root,
            &["add", "--", ".gitattributes", "file.txt", "src/café.txt"],
        );
        git(
            &root,
            &[
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=test",
                "commit",
                "-qm",
                "initial",
            ],
        );
        let target = root.join(".worktrees/filtered");
        create(&root, "filtered", &target).unwrap();
        drain_cache_tasks();
        assert_clean_worktree(&target, "filtered");
        assert!(
            !std::fs::read_dir(root.join(".git/hl-checkout-cache-v2"))
                .map(|entries| {
                    entries
                        .filter_map(std::result::Result::ok)
                        .any(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                })
                .unwrap_or(false)
        );
    }

    #[test]
    fn interrupted_cache_work_is_cleaned() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        init_repository(&root);
        let cache = root.join(".git/hl-checkout-cache-v2");
        let stale_build = cache.join(".tmp-stale-99999999-0");
        let stale_trash = cache.join(".trash-stale-99999999");
        let stale_attributes = cache
            .join(".attributes-99999999-d0b3ccdc19e8a0169d8542fa89ba593266c2c229-0123456789abcdef");
        std::fs::create_dir_all(&stale_build).unwrap();
        std::fs::create_dir_all(&stale_trash).unwrap();
        std::fs::write(stale_build.join("leftover"), []).unwrap();
        std::fs::write(stale_trash.join("leftover"), []).unwrap();
        std::fs::write(&stale_attributes, []).unwrap();

        let target = root.join(".worktrees/cleanup");
        create(&root, "cleanup", &target).unwrap();
        drain_cache_tasks();
        assert_clean_worktree(&target, "cleanup");
        assert!(!stale_build.exists());
        assert!(!stale_trash.exists());
        assert!(!stale_attributes.exists());
        assert!(
            !std::fs::read_dir(&cache)
                .unwrap()
                .filter_map(std::result::Result::ok)
                .any(|entry| entry.file_name().to_string_lossy().contains("stale"))
        );
    }

    #[test]
    fn post_index_change_hooks_fall_back_to_plain_git() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        init_repository(&root);
        let hook = root.join(".git/hooks/post-index-change");
        std::fs::write(&hook, "#!/bin/sh\nexit 0\n").unwrap();
        let target = root.join(".worktrees/hooked");
        create(&root, "hooked", &target).unwrap();
        drain_cache_tasks();
        assert_clean_worktree(&target, "hooked");
        assert!(
            !std::fs::read_dir(root.join(".git/hl-checkout-cache-v2"))
                .map(|mut entries| entries.next().is_some())
                .unwrap_or(false)
        );
    }

    #[test]
    fn worktree_config_boolean_synonyms_fall_back_to_plain_git() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        init_repository(&root);
        std::fs::OpenOptions::new()
            .append(true)
            .open(root.join(".git/config"))
            .and_then(|mut file| {
                use std::io::Write as _;
                write!(file, "\n[extensions]\n\tworktreeConfig = 1\n")
            })
            .unwrap();
        let target = root.join(".worktrees/configured");
        create(&root, "configured", &target).unwrap();
        drain_cache_tasks();
        assert_clean_worktree(&target, "configured");
        assert!(
            !std::fs::read_dir(root.join(".git/hl-checkout-cache-v2"))
                .map(|mut entries| entries.next().is_some())
                .unwrap_or(false)
        );
    }

    #[test]
    fn post_checkout_hooks_run_for_cached_worktrees() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        init_repository(&root);
        let hook = root.join(".git/hooks/post-checkout");
        std::fs::write(
            &hook,
            "#!/bin/sh
printf ran > hook-ran.txt
",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

        let seed = root.join(".worktrees/seed");
        create(&root, "hook-seed", &seed).unwrap();
        drain_cache_tasks();
        assert_eq!(
            std::fs::read_to_string(seed.join("hook-ran.txt")).unwrap(),
            "ran"
        );

        let target = root.join(".worktrees/post-checkout");
        create(&root, "post-checkout", &target).unwrap();
        drain_cache_tasks();
        let status = Command::new("git")
            .current_dir(&target)
            .args(["status", "--short"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&status.stdout), "?? hook-ran.txt\n");
        assert_eq!(
            std::fs::read_to_string(target.join("hook-ran.txt")).unwrap(),
            "ran"
        );
    }

    #[test]
    fn relative_cached_targets_are_resolved_from_the_repository() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        init_repository(&root);
        create(
            &root,
            "relative",
            Path::new(".worktrees").join("relative").as_path(),
        )
        .unwrap();
        drain_cache_tasks();
        assert_clean_worktree(&root.join(".worktrees/relative"), "relative");
    }

    #[test]
    fn post_checkout_hooks_added_by_a_commit_run() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        init_repository(&root);
        git(&root, &["config", "core.hooksPath", ".githooks"]);
        let seed = root.join(".worktrees/seed");
        create(&root, "hook-seed", &seed).unwrap();
        drain_cache_tasks();

        std::fs::create_dir_all(root.join(".githooks")).unwrap();
        let hook = root.join(".githooks/post-checkout");
        std::fs::write(
            &hook,
            "#!/bin/sh
printf ran > hook-ran.txt
",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        git(&root, &["add", "--", ".githooks/post-checkout"]);
        git(
            &root,
            &[
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=test",
                "commit",
                "-qm",
                "add checkout hook",
            ],
        );

        let target = root.join(".worktrees/hooked-target");
        create(&root, "hooked-target", &target).unwrap();
        drain_cache_tasks();
        assert_eq!(
            std::fs::read_to_string(target.join("hook-ran.txt")).unwrap(),
            "ran"
        );
    }

    #[test]
    fn moving_heads_reuse_unchanged_cached_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        init_repository(&root);
        let seed = root.join(".worktrees/seed");
        create(&root, "seed", &seed).unwrap();
        drain_cache_tasks();
        let cached = root.join(".worktrees/cached");
        create(&root, "cached", &cached).unwrap();
        drain_cache_tasks();
        let cached_mtime = std::fs::metadata(cached.join("src/café.txt"))
            .and_then(|metadata| metadata.modified())
            .unwrap();

        std::fs::write(root.join("README.md"), "changed contents\n").unwrap();
        std::fs::write(root.join("new.txt"), "new contents\n").unwrap();
        git(&root, &["add", "--", "README.md", "new.txt"]);
        git(
            &root,
            &[
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=test",
                "commit",
                "-qm",
                "second",
            ],
        );
        let second = root.join(".worktrees/second");
        create(&root, "second", &second).unwrap();
        drain_cache_tasks();
        assert_clean_worktree(&second, "second");
        assert_eq!(
            std::fs::read_to_string(second.join("new.txt")).unwrap(),
            "new contents\n"
        );
        let second_mtime = std::fs::metadata(second.join("src/café.txt"))
            .and_then(|metadata| metadata.modified())
            .unwrap();
        assert_eq!(cached_mtime, second_mtime);
    }

    #[test]
    fn macos_cached_worktrees_are_complete_and_clean() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        init_repository(&root);

        let first = root.join(".worktrees/first");
        create(&root, "cached-first", &first).unwrap();
        drain_cache_tasks();
        assert_clean_worktree(&first, "cached-first");

        let second = root.join(".worktrees/second");
        create(&root, "cached-second", &second).unwrap();
        drain_cache_tasks();
        assert_clean_worktree(&second, "cached-second");

        let common = Command::new("git")
            .current_dir(&root)
            .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
            .output()
            .unwrap();
        let common = String::from_utf8_lossy(&common.stdout).trim().to_owned();
        assert!(PathBuf::from(common).join("hl-checkout-cache-v2").is_dir());
    }
}

#[cfg(test)]
mod checkout_option_tests {
    use super::{checkout_parallel_config, create, prepare_for_removal, run_git_output_with_input};
    use std::net::{TcpListener, TcpStream};
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::time::Duration;

    fn git(root: &Path, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn commit(root: &Path, message: &str) {
        git(root, &["add", "."]);
        git(
            root,
            &[
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=test",
                "commit",
                "-qm",
                message,
            ],
        );
    }

    fn init_file_repository(root: &Path) {
        std::fs::create_dir_all(root).unwrap();
        git(root, &["init", "-q"]);
        std::fs::write(root.join("file.txt"), "contents\n").unwrap();
        commit(root, "initial");
    }

    #[test]
    fn checkout_parallelism_defaults_to_workers_with_a_small_checkout_threshold() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        init_file_repository(&root);
        assert_eq!(checkout_parallel_config(&root), ("0".into(), "250".into()));
        git(&root, &["config", "checkout.workers", "7"]);
        git(
            &root,
            &["config", "checkout.thresholdForParallelism", "500"],
        );
        assert_eq!(checkout_parallel_config(&root), ("7".into(), "500".into()));
    }

    #[test]
    fn sparse_patterns_limit_the_new_worktree_checkout() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("assets")).unwrap();
        git(&root, &["init", "-q"]);
        std::fs::write(root.join("src/keep.rs"), "fn keep() {}\n").unwrap();
        std::fs::write(root.join("assets/drop.bin"), "large\n").unwrap();
        std::fs::write(root.join("sparse.txt"), "/*\n!/assets/\n").unwrap();
        std::fs::write(
            root.join(".hyperlattice.toml"),
            "[worktree]\nsparse_patterns_path = \"sparse.txt\"\n",
        )
        .unwrap();
        commit(&root, "sparse checkout config");

        let target = root.join(".worktrees/sparse");
        let created = create(&root, "sparse/test", &target).unwrap();
        assert!(created.warnings.is_empty(), "{:?}", created.warnings);
        assert!(target.join("src/keep.rs").is_file());
        assert!(!target.join("assets/drop.bin").exists());
        let output = Command::new("git")
            .current_dir(&target)
            .args(["sparse-checkout", "list"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout), "/*\n!/assets/\n");
        let output = Command::new("git")
            .current_dir(&target)
            .args(["status", "--short"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout), "");
    }

    #[test]
    fn sparse_rule_probes_drain_large_input_and_output() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        init_file_repository(&root);
        git(&root, &["sparse-checkout", "set", "--no-cone", "/*"]);
        let mut probes = Vec::new();
        for index in 0..350 {
            let path = format!("vendor/very-long-submodule-path-{index:03}");
            probes.extend_from_slice(path.as_bytes());
            probes.push(0);
            probes.extend_from_slice(path.as_bytes());
            probes.extend_from_slice(b"/ ");
        }
        let output =
            run_git_output_with_input(&root, &["sparse-checkout", "check-rules", "-z"], &probes)
                .expect("large sparse-checkout probe should finish");
        assert_eq!(
            output
                .stdout
                .split(|byte| *byte == 0)
                .filter(|entry| !entry.is_empty())
                .count(),
            700
        );
    }

    #[test]
    fn missing_sparse_pattern_file_creates_no_worktree_or_branch() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        init_file_repository(&root);
        std::fs::write(
            root.join(".hyperlattice.toml"),
            "[worktree]\nsparse_patterns_path = \"missing.txt\"\n",
        )
        .unwrap();
        commit(&root, "missing sparse config");

        let target = root.join(".worktrees/missing");
        let error = create(&root, "sparse/missing", &target).unwrap_err();
        assert!(error.contains("missing.txt"), "{error}");
        assert!(!target.exists());
        let output = Command::new("git")
            .current_dir(&root)
            .args(["branch", "--list", "sparse/missing"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout), "");
    }

    struct GitDaemon {
        child: Child,
        port: u16,
    }

    impl GitDaemon {
        fn start(base: &Path) -> Option<Self> {
            let listener = TcpListener::bind("127.0.0.1:0").ok()?;
            let port = listener.local_addr().ok()?.port();
            drop(listener);
            let child = Command::new("git")
                .args([
                    "daemon",
                    "--export-all",
                    "--reuseaddr",
                    "--listen=127.0.0.1",
                    &format!("--port={port}"),
                    &format!("--base-path={}", base.display()),
                ])
                .arg(base)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok()?;
            let daemon = Self { child, port };
            let address = format!("127.0.0.1:{port}").parse().ok()?;
            for _ in 0..100 {
                if TcpStream::connect_timeout(&address, Duration::from_millis(20)).is_ok() {
                    return Some(daemon);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            drop(daemon);
            None
        }

        fn url(&self, repository: &str) -> String {
            format!("git://127.0.0.1:{}/{repository}", self.port)
        }
    }

    impl Drop for GitDaemon {
        fn drop(&mut self) {
            // Git for Windows starts the server through a launcher. Killing just the
            // launcher leaves git-daemon listening and holding the test runner's pipes.
            #[cfg(windows)]
            if matches!(self.child.try_wait(), Ok(None)) {
                let _ = Command::new("taskkill.exe")
                    .args(["/PID", &self.child.id().to_string(), "/T", "/F"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn init_nested_submodule_fixture(root: &Path, temp: &Path, daemon: &GitDaemon) {
        let nested = temp.join("nested-source");
        init_file_repository(&nested);
        std::fs::write(nested.join("NESTED.md"), "nested\n").unwrap();
        commit(&nested, "nested contents");

        let inner = temp.join("inner-source");
        init_file_repository(&inner);
        std::fs::write(inner.join("INNER.md"), "inner\n").unwrap();
        commit(&inner, "inner contents");
        git(
            &inner,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                &daemon.url("nested-source"),
                "nested",
            ],
        );
        commit(&inner, "nested submodule");

        let vendor = temp.join("vendor-source");
        init_file_repository(&vendor);
        std::fs::write(vendor.join("VENDOR.md"), "vendor\n").unwrap();
        commit(&vendor, "vendor contents");

        std::fs::create_dir_all(root).unwrap();
        git(root, &["init", "-q"]);
        std::fs::write(root.join("README.md"), "outer\n").unwrap();
        commit(root, "outer contents");
        for (repository, path) in [("inner-source", "inner"), ("vendor-source", "vendor/sdk")] {
            git(
                root,
                &[
                    "-c",
                    "protocol.file.allow=always",
                    "submodule",
                    "add",
                    "-q",
                    &daemon.url(repository),
                    path,
                ],
            );
        }
        commit(root, "submodules");
    }

    #[test]
    fn worktree_submodule_modes_control_checkout_depth() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        let Some(daemon) = GitDaemon::start(temp.path()) else {
            eprintln!("git daemon is unavailable; skipping submodule integration test");
            return;
        };
        init_nested_submodule_fixture(&root, temp.path(), &daemon);
        std::fs::write(
            root.join(".hyperlattice.toml"),
            "[worktree]\nsubmodules = \"recursive\"\n",
        )
        .unwrap();
        commit(&root, "recursive submodules");

        let recursive = temp.path().join("worktrees/recursive");
        let created = create(&root, "submodules/recursive", &recursive).unwrap();
        assert!(created.warnings.is_empty(), "{:?}", created.warnings);
        assert!(recursive.join("inner/INNER.md").is_file());
        assert!(recursive.join("inner/nested/NESTED.md").is_file());
        assert!(recursive.join("vendor/sdk/VENDOR.md").is_file());

        std::fs::write(
            root.join(".hyperlattice.toml"),
            "[worktree]\nsubmodules = \"top-level\"\n",
        )
        .unwrap();
        commit(&root, "top-level submodules");
        let top_level = temp.path().join("worktrees/top-level");
        let created = create(&root, "submodules/top-level", &top_level).unwrap();
        assert!(created.warnings.is_empty(), "{:?}", created.warnings);
        assert!(top_level.join("inner/INNER.md").is_file());
        assert!(!top_level.join("inner/nested/NESTED.md").exists());
        assert!(top_level.join("vendor/sdk/VENDOR.md").is_file());

        std::fs::write(
            root.join(".hyperlattice.toml"),
            "[worktree]\nsubmodules = \"none\"\n",
        )
        .unwrap();
        commit(&root, "no submodules");
        let none = temp.path().join("worktrees/none");
        let created = create(&root, "submodules/none", &none).unwrap();
        assert!(created.warnings.is_empty(), "{:?}", created.warnings);
        assert!(!none.join("inner/INNER.md").exists());
        assert!(!none.join("vendor/sdk/VENDOR.md").exists());

        std::fs::write(root.join("sparse.txt"), "/inner/\n").unwrap();
        std::fs::write(
            root.join(".hyperlattice.toml"),
            "[worktree]\nsubmodules = \"recursive\"\nsparse_patterns_path = \"sparse.txt\"\n",
        )
        .unwrap();
        commit(&root, "sparse recursive submodules");
        let sparse = temp.path().join("worktrees/sparse-recursive");
        let created = create(&root, "submodules/sparse-recursive", &sparse).unwrap();
        assert!(created.warnings.is_empty(), "{:?}", created.warnings);
        assert!(!sparse.join(".gitmodules").exists());
        assert!(sparse.join("inner/INNER.md").is_file());
        assert!(sparse.join("inner/nested/NESTED.md").is_file());
        assert!(!sparse.join("vendor/sdk/VENDOR.md").exists());
    }

    #[test]
    fn prepare_for_removal_allows_only_clean_published_submodule_removal() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        let Some(daemon) = GitDaemon::start(temp.path()) else {
            eprintln!("git daemon is unavailable; skipping submodule removal test");
            return;
        };
        init_nested_submodule_fixture(&root, temp.path(), &daemon);
        std::fs::write(
            root.join(".hyperlattice.toml"),
            "[worktree]\nsubmodules = \"recursive\"\n",
        )
        .unwrap();
        commit(&root, "recursive submodules");

        let clean = temp.path().join("worktrees/clean");
        create(&root, "submodules/clean", &clean).unwrap();
        assert!(clean.join("inner/INNER.md").is_file());
        assert!(prepare_for_removal(&clean).unwrap());
        let clean_path = clean.to_string_lossy().into_owned();
        git(&root, &["worktree", "remove", "--force", &clean_path]);
        assert!(!clean.join("inner/INNER.md").exists());

        let dirty = temp.path().join("worktrees/dirty");
        create(&root, "submodules/dirty", &dirty).unwrap();
        std::fs::write(dirty.join("inner/INNER.md"), "dirty\n").unwrap();
        let error = prepare_for_removal(&dirty).unwrap_err();
        assert!(error.contains("local work"), "{error}");
        assert_eq!(
            std::fs::read_to_string(dirty.join("inner/INNER.md")).unwrap(),
            "dirty\n"
        );

        let unpublished = temp.path().join("worktrees/unpublished");
        create(&root, "submodules/unpublished", &unpublished).unwrap();
        std::fs::write(unpublished.join("inner/local.txt"), "local\n").unwrap();
        git(&unpublished.join("inner"), &["add", "local.txt"]);
        git(
            &unpublished.join("inner"),
            &[
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=test",
                "commit",
                "-qm",
                "local submodule commit",
            ],
        );
        let error = prepare_for_removal(&unpublished).unwrap_err();
        assert!(error.contains("not known to be reachable"), "{error}");
        assert!(unpublished.join("inner/.git").exists());

        let hidden = temp.path().join("worktrees/hidden");
        create(&root, "submodules/hidden", &hidden).unwrap();
        git(
            &hidden.join("inner"),
            &["config", "status.showUntrackedFiles", "no"],
        );
        std::fs::write(hidden.join("inner/notes.txt"), "untracked\n").unwrap();
        let error = prepare_for_removal(&hidden).unwrap_err();
        assert!(error.contains("local work"), "{error}");
        assert!(hidden.join("inner/notes.txt").is_file());

        let embedded = temp.path().join("worktrees/embedded");
        create(&root, "submodules/embedded", &embedded).unwrap();
        std::fs::remove_dir_all(embedded.join("inner")).unwrap();
        let clone = Command::new("git")
            .current_dir(&embedded)
            .args(["clone", "-q", &daemon.url("inner-source"), "inner"])
            .output()
            .unwrap();
        assert!(
            clone.status.success(),
            "clone embedded submodule: {}",
            String::from_utf8_lossy(&clone.stderr)
        );
        let error = prepare_for_removal(&embedded).unwrap_err();
        assert!(error.contains("embedded repository metadata"), "{error}");

        let deinitialized = temp.path().join("worktrees/deinitialized");
        create(&root, "submodules/deinitialized", &deinitialized).unwrap();
        std::fs::remove_dir_all(deinitialized.join("inner")).unwrap();
        std::fs::create_dir(deinitialized.join("inner")).unwrap();
        assert!(deinitialized.join("inner").is_dir());
        assert!(!deinitialized.join("inner/.git").exists());
        assert!(prepare_for_removal(&deinitialized).unwrap());
        let deinitialized_path = deinitialized.to_string_lossy().into_owned();
        let ordinary = Command::new("git")
            .current_dir(&root)
            .args(["worktree", "remove", &deinitialized_path])
            .output()
            .unwrap();
        assert!(!ordinary.status.success());
        git(
            &root,
            &["worktree", "remove", "--force", &deinitialized_path],
        );
        assert!(!deinitialized.exists());

        let removed_submodule = temp.path().join("worktrees/removed-submodule");
        create(&root, "submodules/removed-submodule", &removed_submodule).unwrap();
        git(&removed_submodule, &["rm", "-q", "inner"]);
        git(
            &removed_submodule,
            &[
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=test",
                "commit",
                "-qm",
                "remove inner submodule",
            ],
        );
        assert!(!removed_submodule.join("inner").exists());
        assert!(prepare_for_removal(&removed_submodule).unwrap());
        let removed_path = removed_submodule.to_string_lossy().into_owned();
        let ordinary = Command::new("git")
            .current_dir(&root)
            .args(["worktree", "remove", &removed_path])
            .output()
            .unwrap();
        assert!(!ordinary.status.success());
        git(&root, &["worktree", "remove", "--force", &removed_path]);
        assert!(!removed_submodule.exists());

        let retained_unpublished = temp.path().join("worktrees/retained-unpublished");
        create(
            &root,
            "submodules/retained-unpublished",
            &retained_unpublished,
        )
        .unwrap();
        std::fs::write(retained_unpublished.join("inner/local.txt"), "local\n").unwrap();
        git(&retained_unpublished.join("inner"), &["add", "local.txt"]);
        git(
            &retained_unpublished.join("inner"),
            &[
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=test",
                "commit",
                "-qm",
                "local submodule commit",
            ],
        );
        std::fs::remove_dir_all(retained_unpublished.join("inner")).unwrap();
        std::fs::create_dir(retained_unpublished.join("inner")).unwrap();
        let error = prepare_for_removal(&retained_unpublished).unwrap_err();
        assert!(error.contains("not known to be reachable"), "{error}");
        assert!(retained_unpublished.join("inner").is_dir());

        #[cfg(unix)]
        {
            let nested_symlink = temp.path().join("worktrees/nested-symlink");
            create(&root, "submodules/nested-symlink", &nested_symlink).unwrap();
            std::fs::remove_dir_all(nested_symlink.join("inner")).unwrap();
            std::fs::create_dir(nested_symlink.join("inner")).unwrap();
            let inner_modules = super::worktree_gitdir(&nested_symlink)
                .unwrap()
                .join("modules/inner/modules");
            let moved_modules = temp.path().join("moved-inner-modules");
            std::fs::rename(&inner_modules, &moved_modules).unwrap();
            std::os::unix::fs::symlink(&moved_modules, &inner_modules).unwrap();
            let error = prepare_for_removal(&nested_symlink).unwrap_err();
            assert!(error.contains("contains a symlink"), "{error}");
        }
        std::fs::write(root.join("sparse.txt"), "/inner/\n").unwrap();
        std::fs::write(
            root.join(".hyperlattice.toml"),
            "[worktree]\nsparse_patterns_path = \"sparse.txt\"\nsubmodules = \"recursive\"\n",
        )
        .unwrap();
        commit(&root, "sparse recursive submodules");
        let sparse = temp.path().join("worktrees/sparse");
        create(&root, "submodules/sparse", &sparse).unwrap();
        assert!(sparse.join("inner/INNER.md").is_file());
        assert!(prepare_for_removal(&sparse).unwrap());
        let sparse_path = sparse.to_string_lossy().into_owned();
        git(&root, &["worktree", "remove", "--force", &sparse_path]);
        assert!(!sparse.join("inner/INNER.md").exists());

        let uninitialized = temp.path().join("worktrees/uninitialized");
        create(&root, "submodules/uninitialized", &uninitialized).unwrap();
        std::fs::create_dir_all(uninitialized.join("vendor/sdk")).unwrap();
        std::fs::write(uninitialized.join("vendor/sdk/notes.txt"), "local\n").unwrap();
        let error = prepare_for_removal(&uninitialized).unwrap_err();
        assert!(error.contains("not initialized"), "{error}");
        assert!(uninitialized.join("vendor/sdk/notes.txt").is_file());

        std::fs::write(
            root.join(".hyperlattice.toml"),
            "[worktree]\nsubmodules = \"none\"\n",
        )
        .unwrap();
        commit(&root, "no submodules");
        let no_submodules = temp.path().join("worktrees/no-submodules");
        create(&root, "submodules/unpopulated", &no_submodules).unwrap();
        assert!(!prepare_for_removal(&no_submodules).unwrap());
        std::fs::write(no_submodules.join("README.md"), "saved during cleanup\n").unwrap();
        let no_submodules_path = no_submodules.to_string_lossy().into_owned();
        let ordinary = Command::new("git")
            .current_dir(&root)
            .args(["worktree", "remove", &no_submodules_path])
            .output()
            .unwrap();
        assert!(!ordinary.status.success());
        assert!(no_submodules.join("README.md").is_file());

        std::fs::write(
            root.join(".hyperlattice.toml"),
            "[worktree]\nsubmodules = \"recursive\"\n",
        )
        .unwrap();
        commit(&root, "recursive submodules again");
        git(
            &root,
            &["config", "submodule.inner.url", &daemon.url("inner-source")],
        );
        let shared = temp.path().join("worktrees/shared");
        create(&root, "submodules/shared", &shared).unwrap();
        assert!(prepare_for_removal(&shared).unwrap());
        let shared_path = shared.to_string_lossy().into_owned();
        git(&root, &["worktree", "remove", "--force", &shared_path]);
        let configured = Command::new("git")
            .current_dir(&root)
            .args(["config", "--get", "submodule.inner.url"])
            .output()
            .unwrap();
        assert!(configured.status.success());
        assert_eq!(
            String::from_utf8_lossy(&configured.stdout).trim(),
            daemon.url("inner-source")
        );
    }
}

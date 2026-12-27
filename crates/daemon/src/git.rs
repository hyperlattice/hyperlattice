//! Read-only Git access. Nothing here writes to the repository or takes its locks.

use crate::diff::{Content, Data, MAX_TEXT_BYTES};
use hl_core::{Opaque, Repo, RepoId};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub head: Option<String>,
    pub branch: Option<String>,
    /// Paths that differ from `HEAD`, including untracked files that are not ignored.
    pub dirty: BTreeSet<String>,
}

fn git(root: &Path) -> Command {
    let mut command = hl_engine::process::git_command();
    command
        .arg("-C")
        .arg(root)
        .args(["--literal-pathspecs", "-c", "core.quotepath=off"])
        // Without this, `git status` refreshes the index and can block an agent's commit.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::piped());
    command
}

fn output(command: &mut Command) -> Result<Vec<u8>, String> {
    let output = command.output().map_err(|error| format!("git: {error}"))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

/// The worktree that contains `path`, found without starting Git.
pub fn find_worktree(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|dir| dir.join(".git").exists())
        .map(Path::to_owned)
}

pub fn git_dir(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    // Linked worktrees and submodules have a file that points at their directory.
    let text = std::fs::read_to_string(dot_git).ok()?;
    Some(root.join(text.strip_prefix("gitdir:")?.trim()))
}

/// Whether a Git command is part-way through rewriting this worktree.
pub fn is_busy(root: &Path) -> bool {
    git_dir(root).is_some_and(|dir| dir.join("index.lock").exists())
}

/// Reads the state of the whole worktree, or only of `paths` and anything below them.
pub fn status(root: &Path, paths: Option<&[String]>) -> Result<Status, String> {
    let mut command = git(root);
    command.args([
        "status",
        "--porcelain=v2",
        "--branch",
        "--no-ahead-behind",
        "-z",
        "--untracked-files=all",
        "--no-renames",
    ]);
    if let Some(paths) = paths {
        command.arg("--").args(paths);
    }
    Ok(parse_status(&output(&mut command)?))
}

fn parse_status(bytes: &[u8]) -> Status {
    let mut status = Status::default();
    for record in bytes.split(|byte| *byte == 0) {
        let record = String::from_utf8_lossy(record);
        let known = |value: &str| (!value.starts_with('(')).then(|| value.to_owned());
        if let Some(head) = record.strip_prefix("# branch.oid ") {
            status.head = known(head);
        } else if let Some(branch) = record.strip_prefix("# branch.head ") {
            status.branch = known(branch);
        } else {
            let mut parts = record.split(' ');
            let fields = match parts.next() {
                Some("1") => 8,
                Some("u") => 10,
                Some("?") => 1,
                _ => continue,
            };
            // The third field of tracked entries starts with `S` for submodules.
            if fields > 1 && parts.nth(1).is_some_and(|field| field.starts_with('S')) {
                continue;
            }
            if let Some(path) = record.splitn(fields + 1, ' ').nth(fields)
                // A trailing slash is a nested repository, which is its own worktree.
                && !path.ends_with('/')
            {
                status.dirty.insert(path.to_owned());
            }
        }
    }
    status
}

/// Reads files as they are in `revision`. Files that do not exist there map to `None`.
pub fn files_at(
    root: &Path,
    revision: &str,
    paths: &[String],
) -> Result<HashMap<String, Option<Content>>, String> {
    let mut files: HashMap<String, Option<Content>> =
        paths.iter().map(|path| (path.clone(), None)).collect();
    // `cat-file` reads one object per line, so a path with a newline cannot be asked for.
    let asked: Vec<&String> = paths.iter().filter(|path| !path.contains('\n')).collect();
    if asked.is_empty() {
        return Ok(files);
    }
    let mut specs = String::new();
    for path in &asked {
        let _ = writeln!(specs, "{revision}:{path}");
    }
    // Fetch and normalize each distinct blob once, sharing its text across paths.
    let mut wanted = BTreeMap::<String, (usize, Vec<&String>)>::new();
    cat_file(root, "--batch-check", specs, |out| {
        let mut line = Vec::new();
        for path in asked {
            line.clear();
            if out.read_until(b'\n', &mut line)? == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            let line = String::from_utf8_lossy(&line);
            let mut fields = line.trim_end().rsplitn(3, ' ');
            let (Some(size), Some("blob"), Some(oid)) = (
                fields.next().and_then(|size| size.parse::<usize>().ok()),
                fields.next(),
                fields.next(),
            ) else {
                continue;
            };
            if size > MAX_TEXT_BYTES {
                files.insert(
                    path.clone(),
                    Some(Content {
                        hash: format!("git:{oid}"),
                        data: Data::Opaque(Opaque::TooLarge),
                    }),
                );
            } else {
                wanted
                    .entry(oid.to_owned())
                    .or_insert_with(|| (size, Vec::new()))
                    .1
                    .push(path);
            }
        }
        Ok(())
    })?;
    if wanted.is_empty() {
        return Ok(files);
    }
    let mut specs = String::new();
    for oid in wanted.keys() {
        let _ = writeln!(specs, "{oid}");
    }
    // Keep only one raw blob alongside the normalized contents.
    cat_file(root, "--batch", specs, |out| {
        let mut bytes = Vec::new();
        let mut header = String::new();
        for (oid, (size, paths)) in wanted {
            header.clear();
            out.read_line(&mut header)?;
            if header != format!("{oid} blob {size}\n") {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            bytes.resize(size + 1, 0);
            out.read_exact(&mut bytes)?;
            if bytes[size] != b'\n' {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            let content = Content::new(&bytes[..size]);
            for path in paths {
                *files.get_mut(path).unwrap() = Some(content.clone());
            }
        }
        Ok(())
    })?;
    Ok(files)
}

/// Which of these repo-relative paths Git ignores. Files that Git tracks are never ignored.
/// A path that Git refuses to judge counts as ignored.
pub fn ignored<'a>(root: &Path, paths: &BTreeSet<&'a str>) -> BTreeSet<&'a str> {
    if paths.is_empty() {
        return BTreeSet::new();
    }
    let asked: Vec<&'a str> = paths.iter().copied().collect();
    let mut ignored = BTreeSet::new();
    collect_ignored(&asked, &mut ignored, &|batch| check_ignore(root, batch));
    ignored
}

// A path inside a submodule fails the entire batch. Split only failing batches.
fn collect_ignored<'a>(
    paths: &[&'a str],
    ignored: &mut BTreeSet<&'a str>,
    check: &impl Fn(&[&'a str]) -> Result<BTreeSet<&'a str>, String>,
) {
    match check(paths) {
        Ok(found) => ignored.extend(found),
        Err(_) if paths.len() > 1 => {
            let (left, right) = paths.split_at(paths.len() / 2);
            collect_ignored(left, ignored, check);
            collect_ignored(right, ignored, check);
        }
        Err(_) => ignored.extend(paths.iter().copied()),
    }
}

fn check_ignore<'a>(root: &Path, paths: &[&'a str]) -> Result<BTreeSet<&'a str>, String> {
    let error = |error: std::io::Error| format!("git check-ignore: {error}");
    // `./` keeps a name that starts with `:` from being read as a pattern. This command does
    // not accept literal pathspecs.
    let mut input = String::new();
    for path in paths {
        input.push_str("./");
        input.push_str(path);
        input.push('\0');
    }
    let mut child = git(root)
        .args(["--no-literal-pathspecs", "check-ignore", "-z", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(error)?;
    let mut stdin = child.stdin.take().ok_or("git check-ignore has no input")?;
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let output = child.wait_with_output().map_err(error)?;
    writer
        .join()
        .map_err(|_| "git check-ignore writer failed")?
        .map_err(error)?;
    // 1 means that nothing is ignored.
    if !matches!(output.status.code(), Some(0 | 1)) {
        return Err(format!("git check-ignore: {}", output.status));
    }
    let listed: BTreeSet<&[u8]> = output
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|path| path.strip_prefix(b"./"))
        .collect();
    Ok(paths
        .iter()
        .copied()
        .filter(|path| listed.contains(path.as_bytes()))
        .collect())
}

fn cat_file(
    root: &Path,
    mode: &str,
    input: String,
    read: impl FnOnce(&mut BufReader<std::process::ChildStdout>) -> std::io::Result<()>,
) -> Result<(), String> {
    let error = |error: std::io::Error| format!("git cat-file: {error}");
    let mut child = git(root)
        .args(["cat-file", mode])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(error)?;
    let mut stdin = child.stdin.take().ok_or("git cat-file has no input")?;
    // Git answers while it reads, so both pipes have to move at once.
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let stdout = child.stdout.take().ok_or("git cat-file has no output")?;
    let result = read(&mut BufReader::new(stdout));
    let status = child.wait().map_err(error)?;
    writer
        .join()
        .map_err(|_| "git cat-file writer failed")?
        .map_err(error)?;
    if status.success() {
        result.map_err(error)
    } else {
        Err(format!("git cat-file: {status}"))
    }
}

/// The common reference for comparing edits on separate branches without fetching.
pub(crate) fn merge_base(root: &Path, head: &str) -> Option<String> {
    ["refs/remotes/origin/HEAD", "@{upstream}"]
        .into_iter()
        .find_map(|upstream| {
            let data = output(git(root).args(["merge-base", head, upstream])).ok()?;
            let commit = std::str::from_utf8(&data).ok()?.trim();
            matches!(commit.len(), 40 | 64).then(|| commit.to_owned())
        })
}

/// The files that differ between two commits.
pub(crate) fn changed(root: &Path, from: &str, to: &str) -> Result<Vec<String>, String> {
    let args = ["diff", "--name-only", "--no-renames", "-z", from, to, "--"];
    let names = output(git(root).args(args))?;
    let names = names.split(|byte| *byte == 0);
    Ok(names
        .filter(|name| !name.is_empty())
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect())
}

/// Identifies the project a worktree belongs to.
pub fn repo(root: &Path) -> Repo {
    let remote = output(git(root).args(["config", "--get-regexp", r"^remote\..*\.url$"]))
        .ok()
        .and_then(|text| {
            let text = String::from_utf8_lossy(&text).into_owned();
            let remotes: Vec<_> = text
                .lines()
                .filter_map(|line| line.split_once(' '))
                .collect();
            remotes
                .iter()
                .find(|(key, _)| *key == "remote.origin.url")
                .or(remotes.first())
                .and_then(|(_, url)| normalize_remote(url))
        });
    let root_commit = if remote.is_none() {
        output(git(root).args(["rev-list", "--max-parents=0", "HEAD"]))
            .ok()
            .and_then(|text| {
                // Merged histories have several first commits. Any stable choice works.
                String::from_utf8_lossy(&text)
                    .lines()
                    .min()
                    .map(str::to_owned)
            })
    } else {
        None
    };
    let identity = match (&remote, &root_commit) {
        (Some(remote), _) => format!("remote:{remote}"),
        (None, Some(commit)) => format!("commit:{commit}"),
        (None, None) => format!("path:{}", hl_core::paths::identity_text(root)),
    };
    let name = remote
        .as_deref()
        .and_then(|remote| remote.rsplit('/').next())
        .map(str::to_owned)
        .or_else(|| Some(root.file_name()?.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "repository".into());
    Repo {
        id: RepoId::from_u128(id(&format!("repo:{identity}"))),
        name,
        remote,
        root_commit,
    }
}

pub(crate) fn id(text: &str) -> u128 {
    let digest = Sha256::digest(text.as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    u128::from_be_bytes(bytes)
}

/// Reduces a remote URL to `host/owner/name`, so SSH and HTTPS clones match. Credentials are
/// dropped. Remotes on the local disk return `None`, since no other machine can share them.
pub fn normalize_remote(url: &str) -> Option<String> {
    let url = url.trim();
    let (host, path) = if let Some((scheme, rest)) = url.split_once("://") {
        if scheme.eq_ignore_ascii_case("file") {
            return None;
        }
        rest.split_once('/')?
    } else {
        // `git@host:owner/name`, but not `C:\path` or `./path`.
        let (host, path) = url.split_once(':')?;
        if host.len() < 2 || host.contains(['/', '\\']) {
            return None;
        }
        (host, path)
    };
    let host = host.rsplit('@').next()?;
    let host = host
        .split_once(':')
        .map_or(host, |(name, _)| name)
        .to_lowercase();
    let host = match host.as_str() {
        "ssh.github.com" => "github.com".into(),
        "altssh.gitlab.com" => "gitlab.com".into(),
        _ => host,
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if host.is_empty() || path.is_empty() {
        return None;
    }
    // These hosts ignore case in repository names. Others may not.
    let path = match host.as_str() {
        "github.com" | "gitlab.com" | "bitbucket.org" => path.to_lowercase(),
        _ => path.to_owned(),
    };
    Some(format!("{host}/{path}"))
}

#[cfg(test)]
pub(crate) mod testing {
    use std::path::{Path, PathBuf};

    pub fn run(root: &Path, args: &[&str]) -> String {
        let output = hl_engine::process::git_command()
            .arg("-C")
            .arg(root)
            .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// A repository with one commit holding `files`.
    pub fn repository(temp: &Path, files: &[(&str, &str)]) -> PathBuf {
        let root = temp.join("repo");
        std::fs::create_dir_all(&root).unwrap();
        run(&root, &["init", "-q", "-b", "main"]);
        write(&root, files);
        run(&root, &["add", "-A"]);
        run(&root, &["commit", "-qm", "first", "--allow-empty"]);
        root
    }

    pub fn write(root: &Path, files: &[(&str, &str)]) {
        for (path, text) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{repository, run, write};
    use super::*;

    #[test]
    fn status_lists_changes_but_not_ignored_files_or_nested_repositories() {
        let temp = tempfile::tempdir().unwrap();
        let root = repository(
            temp.path(),
            &[
                (".gitignore", "target/\n"),
                ("a b.txt", "one\n"),
                ("gone.txt", "x\n"),
            ],
        );
        write(
            &root,
            &[
                ("a b.txt", "two\n"),
                ("src/new é.rs", "x\n"),
                ("target/out", "x"),
            ],
        );
        std::fs::remove_file(root.join("gone.txt")).unwrap();
        repository(&root.join("nested"), &[("inner.txt", "x\n")]);

        let all = status(&root, None).unwrap();
        assert_eq!(all.branch.as_deref(), Some("main"));
        assert_eq!(all.head, Some(run(&root, &["rev-parse", "HEAD"])));
        assert_eq!(
            all.dirty.iter().map(String::as_str).collect::<Vec<_>>(),
            ["a b.txt", "gone.txt", "src/new é.rs"]
        );
        let some = status(&root, Some(&["src".into()])).unwrap();
        assert_eq!(some.dirty.len(), 1);
        assert_eq!(some.head, all.head);
    }

    #[test]
    fn ignored_files_are_told_apart_from_tracked_ones() {
        let temp = tempfile::tempdir().unwrap();
        let root = repository(temp.path(), &[("kept.log", "x\n")]);
        write(&root, &[(".gitignore", "*.log\nout/\n")]);
        let all = ["a b.log", "kept.log", "out/x", ":a.log", "src/a"].into();
        let expected = ["a b.log", "out/x", ":a.log"].into();
        assert_eq!(ignored(&root, &all), expected);
        assert_eq!(ignored(&root, &["src/a"].into()), [].into());
    }

    #[test]
    fn only_failed_ignore_batches_are_split() {
        let calls = std::cell::Cell::new(0);
        let mut ignored = BTreeSet::new();
        let paths = ["a", "bad", "c", "d", "e", "f", "g", "ignored"];
        collect_ignored(&paths, &mut ignored, &|batch| {
            calls.set(calls.get() + 1);
            if batch.contains(&"bad") {
                return Err("submodule".into());
            }
            Ok(batch.iter().copied().filter(|p| *p == "ignored").collect())
        });
        assert_eq!(ignored, ["bad", "ignored"].into());
        assert_eq!(calls.get(), 7);
    }

    #[test]
    fn repeated_blobs_share_text() {
        let temp = tempfile::tempdir().unwrap();
        let root = repository(
            temp.path(),
            &[("a", "one\n"), ("b", "two\n"), ("c", "one\n")],
        );
        let files = files_at(&root, "HEAD", &["a", "b", "c"].map(str::to_owned)).unwrap();
        let text = |path: &str| files[path].as_ref().unwrap().text().unwrap();
        assert_eq!(text("b"), "two\n");
        assert!(std::ptr::eq(text("a"), text("c")));
    }

    #[test]
    fn files_are_read_from_a_revision() {
        let temp = tempfile::tempdir().unwrap();
        let root = repository(temp.path(), &[("a b.txt", "one\n"), ("empty", "")]);
        let paths = ["empty", "missing", "a b.txt"].map(str::to_owned);
        let files = files_at(&root, "HEAD", &paths).unwrap();
        assert_eq!(files["a b.txt"], Some(Content::new(b"one\n")));
        assert_eq!(files["empty"], Some(Content::new(b"")));
        assert_eq!(files["missing"], None);
    }

    #[test]
    fn remotes_match_across_protocols() {
        let expected = Some("github.com/owner/repo".to_owned());
        for url in [
            "https://github.com/Owner/repo.git",
            "https://user:token@github.com/owner/repo",
            "git@github.com:owner/repo.git",
            "ssh://git@github.com/owner/repo.git",
            "ssh://git@ssh.github.com:443/owner/repo.git",
            "github.com:owner/repo/",
        ] {
            assert_eq!(normalize_remote(url), expected, "{url}");
        }
        assert_eq!(
            normalize_remote("https://git.example.com/Team/Repo").as_deref(),
            Some("git.example.com/Team/Repo")
        );
        for url in [
            "../origin.git",
            r"C:\code\origin",
            "/srv/x.git",
            "file:///srv/x",
        ] {
            assert_eq!(normalize_remote(url), None, "{url}");
        }
    }

    #[test]
    fn clones_without_a_remote_match_by_first_commit() {
        let temp = tempfile::tempdir().unwrap();
        let root = repository(temp.path(), &[("a", "1\n")]);
        run(temp.path(), &["clone", "-q", "repo", "other"]);
        let other = temp.path().join("other");
        // A clone from the local disk has a remote, but not one that identifies the project.
        assert_eq!(repo(&root).id, repo(&other).id);
        run(
            &other,
            &["remote", "set-url", "origin", "git@github.com:o/r.git"],
        );
        let named = repo(&other);
        assert_ne!(named.id, repo(&root).id);
        assert_eq!((named.name.as_str(), named.root_commit), ("r", None));
    }

    #[test]
    fn linked_worktrees_are_found_and_report_their_lock() {
        let temp = tempfile::tempdir().unwrap();
        let root = repository(temp.path(), &[("src/a", "1\n")]);
        run(&root, &["worktree", "add", "-q", "../linked"]);
        let linked = temp.path().join("linked");
        assert_eq!(find_worktree(&linked.join("src/a")), Some(linked.clone()));
        assert!(!is_busy(&linked));
        std::fs::write(git_dir(&linked).unwrap().join("index.lock"), "").unwrap();
        assert!(is_busy(&linked));
        assert!(!is_busy(&root));
    }
}

//! Compares a worktree with what was last seen there and describes the difference.
//!
//! `git status` decides which files matter, so ignored files never show up and a file that
//! was only touched is not a change. The observer remembers the content of every file that
//! differs from `HEAD`. For all others, `HEAD` itself is the last known content.

use crate::diff::{Content, compare};
use crate::git;
use crate::policy::DenyList;
use crate::store::Observed;
use chrono::{DateTime, Utc};
use hl_core::{Author, FileChange, Repo, Worktree};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Beyond this many differing files a worktree is most likely missing a `.gitignore` entry.
pub const MAX_TRACKED: usize = 5000;
/// Above this many paths, asking Git about the whole worktree is cheaper.
const MAX_PATHSPECS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    Everything,
    /// Repo-relative paths of files or folders that may have changed.
    Paths(BTreeSet<String>),
}

struct Tracked {
    content: Option<Content>,
    stamp: Option<Stamp>,
}

type Stamp = (SystemTime, u64);

#[derive(Clone, Debug, Default)]
pub struct Report {
    /// Set when the worktree is new, or its branch or HEAD moved.
    pub moved: Option<Worktree>,
    pub files: Vec<Observed>,
    /// Files left out because the worktree is over `MAX_TRACKED`.
    pub skipped: usize,
}

pub struct Observer {
    root: PathBuf,
    tree: Worktree,
    tracked: HashMap<String, Tracked>,
    /// False until the first look, which adopts existing differences without reporting them.
    known: bool,
    /// Set until the current description of the worktree has been reported.
    announce: bool,
    /// When the last look at the whole worktree started.
    looked: Option<DateTime<Utc>>,
    deny: DenyList,
}

impl Observer {
    /// Starts watching a worktree the daemon has not seen before.
    pub fn new(root: PathBuf, tree: Worktree, deny: DenyList) -> Self {
        Self {
            root,
            tree,
            tracked: HashMap::new(),
            known: false,
            announce: true,
            looked: None,
            deny,
        }
    }

    /// Continues from stored state. The first look then reports what changed in between.
    /// `repo` is the project's current identity, which moves when a remote is added.
    pub fn resume(
        root: PathBuf,
        tree: Worktree,
        repo: Repo,
        tracked: HashMap<String, Option<Content>>,
        deny: DenyList,
    ) -> Self {
        let announce = tree.repo != repo;
        Self {
            root,
            tree: Worktree { repo, ..tree },
            tracked: tracked
                .into_iter()
                .map(|(path, content)| {
                    let stamp = None;
                    (path, Tracked { content, stamp })
                })
                .filter(|(path, _)| !deny.denies(path))
                .collect(),
            known: true,
            announce,
            looked: None,
            deny,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn tree(&self) -> &Worktree {
        &self.tree
    }

    pub fn look(&mut self, scope: &Scope) -> Result<Report, String> {
        let root = self.root.as_path();
        let started = Utc::now();
        let mut paths = match scope {
            Scope::Paths(paths) if self.known && paths.len() <= MAX_PATHSPECS => {
                Some(paths.iter().cloned().collect::<Vec<_>>())
            }
            _ => None,
        };
        let mut status = git::status(root, paths.as_deref())?;
        let moved = status.head != self.tree.head;
        if moved && paths.is_some() {
            // A checkout or commit affects files this scope does not name.
            paths = None;
            status = git::status(root, None)?;
        }

        let clean = self.tracked.keys().filter(|path| {
            !status.dirty.contains(*path)
                && paths.as_ref().is_none_or(|scope| {
                    scope.iter().any(|parent| {
                        path.strip_prefix(parent.as_str())
                            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
                    })
                })
        });
        let mut room = MAX_TRACKED.saturating_sub(self.tracked.len());
        let mut skipped = 0;
        // Read before asking Git anything else, so that a quick second write to the same
        // file is less likely to replace the content of the first.
        let mut contents = Vec::new();
        for path in status.dirty.iter().chain(clean) {
            if self.deny.denies(path) {
                continue;
            }
            let tracked = self.tracked.get(path);
            if tracked.is_none() {
                if room == 0 {
                    skipped += 1;
                    continue;
                }
                room -= 1;
            }
            let file = root.join(path);
            let stamp = stamp(&file);
            let dirty = status.dirty.contains(path);
            if paths.is_none()
                && dirty
                && stamp.is_some()
                && tracked.is_some_and(|tracked| tracked.stamp == stamp)
            {
                continue;
            }
            // Its writer may have locked it. The next event or sweep reads it.
            let Ok(current) = read(root, path) else {
                continue;
            };
            let modified = stamp.map(|(modified, _)| DateTime::<Utc>::from(modified));
            if !dirty && modified.is_some_and(|modified| modified >= started) {
                // Written since Git called it clean. That write causes another look.
                continue;
            }
            let at = self.written_at(path, &file);
            contents.push((path.clone(), dirty, stamp, current, at));
        }

        let unknown: Vec<String> = contents
            .iter()
            .map(|(path, ..)| path)
            .filter(|path| !self.tracked.contains_key(*path))
            .cloned()
            .collect();
        let mut at_head = match &status.head {
            Some(head) if self.known => git::files_at(root, head, &unknown)?,
            _ => HashMap::new(),
        };
        // After a soft reset or an amended commit, files differ from the new `HEAD` without
        // having been written.
        let at_old_head = match &self.tree.head {
            Some(head) if moved && self.known => {
                git::files_at(root, head, &unknown).unwrap_or_default()
            }
            _ => HashMap::new(),
        };

        let mut files = Vec::new();
        for (path, dirty, stamp, current, at) in contents {
            let tracked = self.tracked.get_mut(&path);
            let change = match (dirty, tracked) {
                (true, Some(tracked)) if tracked.content == current => {
                    tracked.stamp = stamp;
                    continue;
                }
                (true, Some(tracked)) => Some(tracked.content.take()),
                (true, None) => {
                    let head = at_head.remove(&path).flatten();
                    if self.known && head == current {
                        // Only its mode or line endings differ.
                        continue;
                    }
                    let carried = at_old_head
                        .get(&path)
                        .is_some_and(|content| *content == current);
                    (self.known && !carried).then_some(head)
                }
                // Committed, reverted, or replaced by a checkout.
                (false, Some(tracked)) => {
                    (!moved && tracked.content != current).then(|| tracked.content.take())
                }
                (false, None) => continue,
            };
            let change = change.map(|before| {
                let (kind, body) = compare(before.as_ref(), current.as_ref());
                let change = FileChange {
                    worktree: self.tree.id,
                    path: path.clone(),
                    kind,
                    body,
                    before: before.as_ref().map(|content| content.hash.clone()),
                    after: current.as_ref().map(|content| content.hash.clone()),
                    author: Author::Unknown,
                };
                let contents = before.into_iter().chain(current.iter().cloned()).collect();
                (at, change, contents)
            });
            let (change, contents) = match change {
                Some((at, change, contents)) => (Some((at, change)), contents),
                None => (None, Vec::new()),
            };
            if dirty {
                self.tracked.insert(
                    path.clone(),
                    Tracked {
                        content: current.clone(),
                        stamp,
                    },
                );
            } else {
                self.tracked.remove(&path);
            }
            files.push(Observed {
                path,
                state: dirty.then_some(current),
                change,
                contents,
            });
        }
        files.sort_by_key(|file| file.change.as_ref().map(|(at, _)| *at));

        let renamed = status.branch != self.tree.branch;
        let announce = std::mem::take(&mut self.announce);
        self.known = true;
        if paths.is_none() {
            self.looked = Some(started);
        }
        self.tree.head = status.head;
        self.tree.branch = status.branch;
        Ok(Report {
            moved: (announce || moved || renamed).then(|| self.tree.clone()),
            files,
            skipped,
        })
    }

    /// When the file was last written. A deleted file is dated by its folder, which records
    /// the removal. A file moved into place keeps the time of an earlier write, so times
    /// from before the file was last seen do not count.
    fn written_at(&self, path: &str, file: &Path) -> DateTime<Utc> {
        let now = Utc::now();
        let modified = |path: &Path| std::fs::symlink_metadata(path)?.modified();
        let seen = self
            .tracked
            .get(path)
            .and_then(|tracked| tracked.stamp)
            .map(|(modified, _)| modified.into());
        let earliest = seen
            .max(self.looked)
            .unwrap_or(now - chrono::Duration::days(7));
        modified(file)
            .or_else(|_| modified(file.parent().unwrap_or(file)))
            .map(DateTime::<Utc>::from)
            .ok()
            .filter(|at| *at >= earliest && *at <= now)
            .unwrap_or(now)
    }
}

fn stamp(path: &Path) -> Option<Stamp> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// Whether a folder on the way to `path` is a link. When a folder is replaced by one, Git
/// calls the files in it deleted, but opening them would read wherever the link leads.
pub(crate) fn behind_link(root: &Path, path: &str) -> bool {
    path.match_indices('/').any(|(end, _)| {
        std::fs::symlink_metadata(root.join(&path[..end])).is_ok_and(|meta| meta.is_symlink())
    })
}

fn read(root: &Path, path: &str) -> std::io::Result<Option<Content>> {
    if behind_link(root, path) {
        return Ok(None);
    }
    let path = &root.join(path);
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    if meta.is_dir() {
        return Ok(None);
    }
    if meta.is_symlink() {
        // Like Git, show where a link points. Following it could read outside the worktree.
        let target = std::fs::read_link(path)?;
        return Ok(Some(Content::new(target.to_string_lossy().as_bytes())));
    }
    if !meta.is_file() {
        return Ok(None);
    }
    if meta.len() > crate::diff::MAX_TEXT_BYTES as u64 {
        return Ok(Some(Content::large(meta.len(), meta.modified().ok())));
    }
    std::fs::read(path).map(|bytes| Some(Content::new(&bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::testing::{repository, run, write};
    use hl_core::{Body, ChangeKind, WorktreeId};

    fn tree(root: &Path) -> Worktree {
        Worktree {
            id: WorktreeId::from_u128(1),
            repo: git::repo(root),
            machine: hl_core::MachineId::from_u128(1),
            path: Some(root.to_owned()),
            branch: None,
            head: None,
        }
    }

    fn deny() -> DenyList {
        DenyList::new::<&str>(&[]).unwrap()
    }

    /// A repository that has had its first look.
    fn observed(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf, Observer) {
        let temp = tempfile::tempdir().unwrap();
        let root = repository(temp.path(), files);
        let mut observer = Observer::new(root.clone(), tree(&root), deny());
        let first = observer.look(&Scope::Everything).unwrap();
        assert!(first.moved.is_some());
        assert!(first.files.iter().all(|file| file.change.is_none()));
        (temp, root, observer)
    }

    fn changes(report: &Report) -> Vec<(&str, ChangeKind)> {
        report
            .files
            .iter()
            .filter_map(|file| file.change.as_ref())
            .map(|(_, change)| (change.path.as_str(), change.kind))
            .collect()
    }

    fn paths(paths: &[&str]) -> Scope {
        Scope::Paths(paths.iter().map(|path| (*path).to_owned()).collect())
    }

    #[test]
    fn each_write_is_reported_once_against_the_previous_content() {
        let (_temp, root, mut observer) = observed(&[("a.txt", "one\n")]);
        write(&root, &[("a.txt", "one\ntwo\n")]);
        let report = observer.look(&paths(&["a.txt"])).unwrap();
        assert_eq!(changes(&report), [("a.txt", ChangeKind::Modified)]);
        write(&root, &[("a.txt", "one\ntwo\nthree\n")]);
        let report = observer.look(&paths(&["a.txt"])).unwrap();
        let (_, change) = report.files[0].change.as_ref().unwrap();
        let Body::Hunks(hunks) = &change.body else {
            panic!("expected hunks");
        };
        assert_eq!(hunks[0].lines, [" one", " two", "+three"]);
        for scope in [paths(&["a.txt"]), Scope::Everything] {
            assert_eq!(changes(&observer.look(&scope).unwrap()), []);
        }
    }

    #[test]
    fn explicit_events_reread_files_even_when_the_stamp_matches() {
        let (_temp, root, mut observer) = observed(&[("a", "base")]);
        let scope = paths(&["a"]);
        write(&root, &[("a", "first")]);
        observer.look(&scope).unwrap();
        let file = root.join("a");
        let modified = file.metadata().unwrap().modified().unwrap();
        write(&root, &[("a", "other")]);
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert_eq!(stamp(&file), observer.tracked["a"].stamp);
        let report = observer.look(&scope).unwrap();
        assert_eq!(changes(&report), [("a", ChangeKind::Modified)]);
        assert_eq!(report.files[0].contents[0].text(), Some("first"));
        assert_eq!(report.files[0].contents[1].text(), Some("other"));
    }

    #[test]
    fn existing_differences_are_adopted_on_the_first_look() {
        let temp = tempfile::tempdir().unwrap();
        let root = repository(temp.path(), &[("a.txt", "one\n")]);
        write(&root, &[("a.txt", "dirty\n"), ("new.txt", "x\n")]);
        let mut observer = Observer::new(root.clone(), tree(&root), deny());
        let report = observer.look(&Scope::Everything).unwrap();
        assert_eq!(changes(&report), []);
        assert_eq!(report.files.len(), 2);
        std::fs::remove_file(root.join("new.txt")).unwrap();
        let report = observer.look(&paths(&["new.txt"])).unwrap();
        assert_eq!(changes(&report), [("new.txt", ChangeKind::Deleted)]);
    }

    #[test]
    fn a_resumed_observer_reports_only_what_changed_while_it_was_away() {
        let (_temp, root, mut observer) = observed(&[("a.txt", "1\n"), ("b.txt", "1\n")]);
        write(&root, &[("a.txt", "2\n")]);
        let report = observer.look(&Scope::Everything).unwrap();
        let stored = report
            .files
            .iter()
            .filter_map(|file| Some((file.path.clone(), file.state.clone()?)))
            .collect::<HashMap<_, _>>();
        let tree = observer.tree().clone();
        drop(observer);
        write(&root, &[("b.txt", "2\n")]);
        let mut resumed = Observer::resume(root.clone(), tree.clone(), tree.repo, stored, deny());
        let report = resumed.look(&Scope::Everything).unwrap();
        assert_eq!(changes(&report), [("b.txt", ChangeKind::Modified)]);
        assert!(report.moved.is_none());
    }

    #[test]
    fn commits_and_branch_switches_are_not_edits() {
        let (_temp, root, mut observer) = observed(&[("a.txt", "main\n")]);
        run(&root, &["checkout", "-qb", "other"]);
        write(&root, &[("a.txt", "other\n"), ("extra.txt", "x\n")]);
        let report = observer.look(&Scope::Everything).unwrap();
        assert_eq!(changes(&report).len(), 2);
        assert_eq!(report.moved.unwrap().branch.as_deref(), Some("other"));

        run(&root, &["add", "-A"]);
        run(&root, &["commit", "-qm", "second"]);
        let report = observer.look(&paths(&["a.txt"])).unwrap();
        assert_eq!(changes(&report), []);
        assert!(report.moved.is_some());
        assert!(observer.tracked.is_empty());

        run(&root, &["checkout", "-q", "main"]);
        let report = observer.look(&paths(&["a.txt", "extra.txt"])).unwrap();
        assert_eq!(changes(&report), []);
        assert_eq!(report.moved.unwrap().branch.as_deref(), Some("main"));

        run(&root, &["reset", "-q", "--soft", "other"]);
        assert_eq!(changes(&observer.look(&Scope::Everything).unwrap()), []);
        write(&root, &[("a.txt", "edited\n")]);
        let report = observer.look(&paths(&["a.txt"])).unwrap();
        let (_, change) = report.files[0].change.as_ref().unwrap();
        assert_eq!(change.before, Some(Content::new(b"main\n").hash));
    }

    #[test]
    fn a_rebase_reports_nothing_when_it_only_replays_commits() {
        let (_temp, root, mut observer) = observed(&[("a.txt", "1\n"), ("b.txt", "1\n")]);
        run(&root, &["checkout", "-qb", "feature"]);
        write(&root, &[("a.txt", "feature\n")]);
        run(&root, &["commit", "-qam", "feature"]);
        run(&root, &["checkout", "-q", "main"]);
        write(&root, &[("b.txt", "main\n")]);
        run(&root, &["commit", "-qam", "main"]);
        run(&root, &["checkout", "-q", "feature"]);
        observer.look(&Scope::Everything).unwrap();
        run(&root, &["rebase", "-q", "main"]);
        let report = observer.look(&paths(&["a.txt", "b.txt"])).unwrap();
        assert_eq!(changes(&report), []);
        assert!(report.moved.is_some());
    }

    #[test]
    fn a_write_keeps_its_time_when_another_file_was_looked_at_since() {
        let (_temp, root, mut observer) = observed(&[("a", "1\n"), ("b", "1\n")]);
        write(&root, &[("a", "2\n"), ("b", "2\n")]);
        let modified = std::fs::metadata(root.join("a")).unwrap().modified();
        let written = DateTime::<Utc>::from(modified.unwrap());
        observer.look(&paths(&["b"])).unwrap();
        let report = observer.look(&paths(&["a"])).unwrap();
        assert_eq!(report.files[0].change.as_ref().unwrap().0, written);
    }

    #[test]
    fn a_rename_is_a_removal_and_an_addition() {
        let (_temp, root, mut observer) = observed(&[("dir/a.txt", "1\n"), ("dir/b.txt", "2\n")]);
        std::fs::rename(root.join("dir"), root.join("moved")).unwrap();
        // Watchers name only the folders.
        let report = observer.look(&paths(&["dir", "moved"])).unwrap();
        let mut found = changes(&report);
        found.sort_by_key(|(path, _)| *path);
        assert_eq!(
            found,
            [
                ("dir/a.txt", ChangeKind::Deleted),
                ("dir/b.txt", ChangeKind::Deleted),
                ("moved/a.txt", ChangeKind::Added),
                ("moved/b.txt", ChangeKind::Added),
            ]
        );
    }

    #[test]
    fn denied_and_ignored_files_are_never_read() {
        let (_temp, root, mut observer) = observed(&[(".gitignore", "out/\n")]);
        write(
            &root,
            &[
                (".env", "TOKEN=1\n"),
                ("secrets/a.txt", "x\n"),
                ("out/a.txt", "x\n"),
                ("ok.txt", "x\n"),
            ],
        );
        let report = observer
            .look(&paths(&[".env", "secrets/a.txt", "out/a.txt", "ok.txt"]))
            .unwrap();
        assert_eq!(report.files.len(), 1);
        assert_eq!(changes(&report), [("ok.txt", ChangeKind::Added)]);
        assert_eq!(observer.look(&Scope::Everything).unwrap().files.len(), 0);
    }

    #[test]
    fn binary_files_and_line_endings_are_handled() {
        let (_temp, root, mut observer) = observed(&[("a.txt", "1\n2\n")]);
        std::fs::write(root.join("a.txt"), "1\r\n2\r\n").unwrap();
        std::fs::write(root.join("b.bin"), [0, 1, 2]).unwrap();
        let report = observer.look(&paths(&["a.txt", "b.bin"])).unwrap();
        assert_eq!(changes(&report), [("b.bin", ChangeKind::Added)]);
        let (_, change) = report.files[0].change.as_ref().unwrap();
        assert_eq!(change.body, Body::Opaque(hl_core::Opaque::Binary));
    }

    #[cfg(unix)]
    #[test]
    fn links_out_of_the_worktree_are_not_followed() {
        let (temp, root, mut observer) = observed(&[("a.txt", "1\n")]);
        let outside = temp.path().join("outside.txt");
        std::fs::write(&outside, "private\n").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        let report = observer.look(&paths(&["link"])).unwrap();
        let content = report.files[0].state.clone().flatten().unwrap();
        assert_eq!(content.text(), outside.to_str());
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_replaced_by_a_link_is_not_read_through_it() {
        let (temp, root, mut observer) = observed(&[("dir/a.txt", "1\n")]);
        let outside = temp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("a.txt"), "private\n").unwrap();
        std::fs::remove_dir_all(root.join("dir")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("dir")).unwrap();
        let report = observer.look(&Scope::Everything).unwrap();
        let (_, change) = report
            .files
            .iter()
            .find(|file| file.path == "dir/a.txt")
            .and_then(|file| file.change.as_ref())
            .unwrap();
        assert_eq!(change.kind, ChangeKind::Deleted);
    }
}

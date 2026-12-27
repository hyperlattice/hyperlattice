//! Runs an [`Observer`] on its own thread, woken by file system events.
//!
//! Watchers drop events on busy trees, so a periodic sweep looks at everything.

use crate::git;
use crate::observer::{Observer, Report, Scope};
use hl_core::WorktreeId;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use notify::{EventKind, RecursiveMode, Watcher as _};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// How long a file must be quiet before it is read.
    pub debounce: Duration,
    pub sweep: Duration,
}

/// Steady writes still get reported after this many debounce periods.
const MAX_DEBOUNCES: u32 = 4;
/// Other programs run `git status` often, and each run can touch the index.
const GIT_INTERVAL: Duration = Duration::from_millis(500);
/// A stale `index.lock` must not silence a worktree for good.
const MAX_BUSY: Duration = Duration::from_secs(10);

pub enum Outcome {
    Report(Box<Report>),
    Failed(String),
    /// The worktree no longer exists. The thread has ended.
    Gone,
}

#[derive(Debug, PartialEq, Eq)]
enum Poke {
    /// Worktree-relative, with forward slashes, ready for the observer.
    Path(String),
    /// HEAD or the index moved.
    Git,
    /// The operating system dropped events.
    Rescan,
    Stop,
}

/// A running watcher. Dropping it stops the thread.
pub struct Watcher {
    pokes: Sender<Poke>,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        let _ = self.pokes.send(Poke::Stop);
    }
}

impl Watcher {
    /// `observer` is built on the new thread, because identifying a repository runs Git.
    pub fn start(
        observer: impl FnOnce() -> Observer + Send + 'static,
        timing: Timing,
        report: impl Fn(WorktreeId, Outcome) + Send + 'static,
    ) -> std::io::Result<Self> {
        let (pokes, incoming) = channel();
        let watch_pokes = pokes.clone();
        std::thread::Builder::new()
            .name("worktree".into())
            .spawn(move || run(observer(), timing, &watch_pokes, &incoming, &report))?;
        Ok(Self { pokes })
    }
}

fn run(
    mut observer: Observer,
    timing: Timing,
    pokes: &Sender<Poke>,
    incoming: &Receiver<Poke>,
    report: &dyn Fn(WorktreeId, Outcome),
) {
    let id = observer.tree().id;
    let root = observer.root().to_owned();
    let mut files = match FileWatch::new(&root, pokes, !cfg!(target_os = "linux")) {
        Ok(files) => Some(files),
        Err(error) => {
            // Sweeps still find every change, only later.
            report(id, Outcome::Failed(format!("cannot watch files: {error}")));
            None
        }
    };
    let dot_git = root.join(".git");
    let mut look = |scope: &Scope| -> bool {
        if !dot_git.exists() {
            report(id, Outcome::Gone);
            return false;
        }
        match observer.look(scope) {
            Ok(found) => report(id, Outcome::Report(Box::new(found))),
            Err(error) => report(id, Outcome::Failed(error)),
        }
        true
    };

    wait_until_free(&root);
    if !look(&Scope::Everything) {
        return;
    }
    let mut next_sweep = Instant::now() + timing.sweep;
    let mut last_git = Instant::now();
    loop {
        let mut batch = Batch::default();
        match incoming.recv_timeout(next_sweep.saturating_duration_since(Instant::now())) {
            Ok(poke) => batch.add(poke),
            Err(RecvTimeoutError::Timeout) => batch.everything = true,
            Err(RecvTimeoutError::Disconnected) => return,
        }
        // Collect until writes pause, so that one save is one change.
        let deadline = Instant::now() + timing.debounce * MAX_DEBOUNCES;
        while !batch.stop {
            let wait = timing
                .debounce
                .min(deadline.saturating_duration_since(Instant::now()));
            // recv_timeout(0) still succeeds while writers keep the queue full.
            if wait.is_zero() {
                break;
            }
            match incoming.recv_timeout(wait) {
                Ok(poke) => batch.add(poke),
                Err(_) => break,
            }
        }
        if batch.stop {
            return;
        }
        if batch.git
            && let Some(wait) = GIT_INTERVAL.checked_sub(last_git.elapsed())
        {
            std::thread::sleep(wait);
        }
        // During a checkout, files change before HEAD does.
        if wait_until_free(&root) {
            std::thread::sleep(timing.debounce);
        }
        while !batch.stop
            && Instant::now() < deadline
            && let Ok(poke) = incoming.try_recv()
        {
            batch.add(poke);
        }
        if batch.stop {
            return;
        }
        if let Some(files) = &mut files {
            files.follow(&batch.paths);
        }
        let scope = batch.into_scope(next_sweep);
        if matches!(scope, Scope::Everything) {
            last_git = Instant::now();
        }
        if !look(&scope) {
            return;
        }
        // A slow scan should not immediately trigger another idle sweep.
        if matches!(scope, Scope::Everything) {
            next_sweep = Instant::now() + timing.sweep;
        }
    }
}

#[derive(Default)]
struct Batch {
    paths: BTreeSet<String>,
    git: bool,
    everything: bool,
    stop: bool,
}

impl Batch {
    fn add(&mut self, poke: Poke) {
        match poke {
            Poke::Path(path) => {
                self.paths.insert(path);
            }
            Poke::Git => self.git = true,
            Poke::Rescan => self.everything = true,
            Poke::Stop => self.stop = true,
        }
    }

    fn into_scope(self, next_sweep: Instant) -> Scope {
        // A queued path can win the receive even when the sweep is overdue.
        if self.everything || self.git || Instant::now() >= next_sweep {
            Scope::Everything
        } else {
            Scope::Paths(self.paths)
        }
    }
}

/// Waits for a running Git command to finish. Returns whether there was one.
fn wait_until_free(root: &Path) -> bool {
    let started = Instant::now();
    let mut waited = false;
    let mut delay = Duration::from_millis(50);
    while started.elapsed() < MAX_BUSY && git::is_busy(root) {
        waited = true;
        std::thread::sleep(delay.min(MAX_BUSY.saturating_sub(started.elapsed())));
        delay = (delay * 2).min(Duration::from_millis(400));
    }
    waited
}

/// `path` below `root` with forward slashes, or `None` if it is elsewhere.
pub fn relative(root: &Path, path: &Path) -> Option<String> {
    let mut rest = path.components();
    for expected in root.components() {
        let found = rest.next()?;
        let (found, expected) = (found.as_os_str(), expected.as_os_str());
        if found == expected {
            continue;
        }
        if !cfg!(any(windows, target_os = "macos"))
            || hl_core::paths::identity_text(Path::new(found)).to_lowercase()
                != hl_core::paths::identity_text(Path::new(expected)).to_lowercase()
        {
            return None;
        }
    }
    let mut result = String::with_capacity(rest.as_path().as_os_str().len());
    for part in rest {
        if !result.is_empty() {
            result.push('/');
        }
        result.push_str(&part.as_os_str().to_string_lossy());
    }
    Some(result)
}

struct FileWatch {
    root: PathBuf,
    watcher: notify::RecommendedWatcher,
    /// Linux needs one watch per folder, so there ignored folders are left out. The other
    /// systems watch a whole tree at no extra cost.
    recursive: bool,
}

impl FileWatch {
    fn new(root: &Path, pokes: &Sender<Poke>, recursive: bool) -> notify::Result<Self> {
        let pokes = pokes.clone();
        let git_dir = git::git_dir(root);
        let filter = Filter::new(root, git_dir.as_deref());
        let handler = move |event: notify::Result<notify::Event>| {
            let Ok(event) = event else {
                let _ = pokes.send(Poke::Rescan);
                return;
            };
            if event.need_rescan() {
                let _ = pokes.send(Poke::Rescan);
            }
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            for path in event.paths {
                if let Some(poke) = filter.poke(&path) {
                    let _ = pokes.send(poke);
                }
            }
        };
        let mut watch = Self {
            root: root.to_owned(),
            watcher: notify::recommended_watcher(handler)?,
            recursive,
        };
        if recursive {
            watch.watcher.watch(root, RecursiveMode::Recursive)?;
        } else {
            watch.add_folders(root)?;
        }
        if let Some(dir) = git_dir
            && (!recursive || relative(root, &dir).is_none())
        {
            watch.watcher.watch(&dir, RecursiveMode::NonRecursive)?;
        }
        Ok(watch)
    }

    /// Watches folders that appeared since the last batch.
    fn follow(&mut self, paths: &BTreeSet<String>) {
        if self.recursive {
            return;
        }
        for path in paths {
            let path = self.root.join(path);
            if path.is_dir() {
                let _ = self.add_folders(&path);
            }
        }
    }

    fn add_folders(&mut self, start: &Path) -> notify::Result<()> {
        let folders = ignore::WalkBuilder::new(start)
            .hidden(false)
            .filter_entry(|entry| entry.file_name() != ".git")
            .build()
            .flatten()
            .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_dir()));
        for folder in folders {
            self.watcher
                .watch(folder.path(), RecursiveMode::NonRecursive)?;
        }
        Ok(())
    }
}

/// A quick check that keeps build output from waking the observer. `git status` still has
/// the last word on what is ignored.
struct Filter {
    root: PathBuf,
    /// A linked worktree's Git files can be outside its root.
    linked: Option<PathBuf>,
    ignore: Gitignore,
}

impl Filter {
    fn new(root: &Path, git_dir: Option<&Path>) -> Self {
        let mut builder = GitignoreBuilder::new(root);
        builder.add(root.join(".gitignore"));
        if let Some(dir) = git_dir {
            builder.add(dir.join("info").join("exclude"));
        }
        Self {
            root: root.to_owned(),
            linked: git_dir
                .filter(|dir| *dir != root.join(".git"))
                .map(Path::to_owned),
            ignore: builder.build().unwrap_or_else(|_| Gitignore::empty()),
        }
    }

    fn poke(&self, path: &Path) -> Option<Poke> {
        let git_event = |name: &str| matches!(name, "HEAD" | "index").then_some(Poke::Git);
        if let Some(dir) = &self.linked
            && let Some(name) = relative(dir, path)
        {
            return git_event(&name);
        }
        // A root event or unknown location needs a sweep. Never pass it to the matcher.
        let Some(path) = relative(&self.root, path).filter(|path| !path.is_empty()) else {
            return Some(Poke::Rescan);
        };
        let (first, rest) = path.split_once('/').unwrap_or((&path, ""));
        if first == ".git"
            || (cfg!(any(windows, target_os = "macos")) && first.eq_ignore_ascii_case(".git"))
        {
            return git_event(rest);
        }
        if self
            .ignore
            .matched_path_or_any_parents(Path::new(&path), false)
            .is_ignore()
        {
            return None;
        }
        Some(Poke::Path(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::testing::{repository, run, write};
    use crate::policy::DenyList;
    use hl_core::Worktree;

    const TIMING: Timing = Timing {
        debounce: Duration::from_millis(50),
        sweep: Duration::from_secs(600),
    };

    fn observer(root: &Path) -> Observer {
        let tree = Worktree {
            id: WorktreeId::from_u128(1),
            repo: git::repo(root),
            machine: hl_core::MachineId::from_u128(1),
            path: Some(root.to_owned()),
            branch: None,
            head: None,
        };
        Observer::new(root.to_owned(), tree, DenyList::new::<&str>(&[]).unwrap())
    }

    fn start(root: &Path) -> (Watcher, Receiver<Outcome>) {
        let (sender, outcomes) = channel();
        let root = root.to_owned();
        let watcher = Watcher::start(
            move || observer(&root),
            TIMING,
            move |_, outcome| {
                let _ = sender.send(outcome);
            },
        )
        .unwrap();
        let Ok(Outcome::Report(first)) = outcomes.recv_timeout(Duration::from_secs(10)) else {
            panic!("no first look");
        };
        assert!(first.moved.is_some());
        (watcher, outcomes)
    }

    fn next_change(outcomes: &Receiver<Outcome>) -> String {
        loop {
            match outcomes.recv_timeout(Duration::from_secs(10)) {
                Ok(Outcome::Report(report)) => {
                    if let Some((_, change)) =
                        report.files.iter().find_map(|file| file.change.as_ref())
                    {
                        return change.path.clone();
                    }
                }
                Ok(Outcome::Failed(error)) => panic!("{error}"),
                _ => panic!("no change arrived"),
            }
        }
    }

    #[test]
    fn edits_are_reported_without_waiting_for_a_sweep() {
        let temp = tempfile::tempdir().unwrap();
        let root = repository(temp.path(), &[("a.txt", "1\n"), (".gitignore", "out/\n")]);
        let (_watcher, outcomes) = start(&root);
        write(
            &root,
            &[("out/build.log", "x\n"), ("src/deep/new.txt", "x\n")],
        );
        assert_eq!(next_change(&outcomes), "src/deep/new.txt");
        write(&root, &[("a.txt", "2\n")]);
        assert_eq!(next_change(&outcomes), "a.txt");
    }

    #[test]
    fn a_checkout_moves_head_without_reporting_edits() {
        let temp = tempfile::tempdir().unwrap();
        let root = repository(temp.path(), &[("a.txt", "1\n")]);
        run(&root, &["checkout", "-qb", "other"]);
        write(&root, &[("a.txt", "2\n")]);
        run(&root, &["commit", "-qam", "second"]);
        let (_watcher, outcomes) = start(&root);
        run(&root, &["checkout", "-q", "main"]);
        loop {
            let Ok(Outcome::Report(report)) = outcomes.recv_timeout(Duration::from_secs(10)) else {
                panic!("the branch switch was not reported");
            };
            assert!(report.files.iter().all(|file| file.change.is_none()));
            if let Some(tree) = report.moved {
                assert_eq!(tree.branch.as_deref(), Some("main"));
                break;
            }
        }
    }

    #[test]
    fn a_removed_worktree_ends_its_watcher() {
        let temp = tempfile::tempdir().unwrap();
        let root = repository(temp.path(), &[("a.txt", "1\n")]);
        run(&root, &["worktree", "add", "-q", "../linked"]);
        let linked = temp.path().join("linked");
        let (_watcher, outcomes) = start(&linked);
        run(&root, &["worktree", "remove", "--force", "../linked"]);
        let gone = std::iter::from_fn(|| outcomes.recv_timeout(Duration::from_secs(10)).ok())
            .any(|outcome| matches!(outcome, Outcome::Gone));
        assert!(gone);
    }

    /// Linux uses this path. It behaves the same everywhere, so it is tested everywhere.
    #[test]
    fn watching_folder_by_folder_skips_ignored_ones_and_follows_new_ones() {
        let temp = tempfile::tempdir().unwrap();
        let root = repository(
            temp.path(),
            &[("src/a.txt", "1\n"), (".gitignore", "out/\n")],
        );
        write(&root, &[("out/deep/x", "x")]);
        let (sender, pokes) = channel();
        let mut watch = FileWatch::new(&root, &sender, false).unwrap();
        let mut batch = Batch::default();
        let wait_for = |path: &str, batch: &mut Batch| {
            while !batch.paths.contains(path) {
                let poke = pokes.recv_timeout(Duration::from_secs(10)).expect(path);
                batch.add(poke);
            }
        };
        write(&root, &[("out/deep/x", "y"), ("src/a.txt", "2\n")]);
        wait_for("src/a.txt", &mut batch);
        assert!(!batch.paths.iter().any(|path| path.starts_with("out/")));
        std::fs::create_dir(root.join("fresh")).unwrap();
        wait_for("fresh", &mut batch);
        watch.follow(&batch.paths);
        write(&root, &[("fresh/b.txt", "1\n")]);
        wait_for("fresh/b.txt", &mut batch);
    }

    #[test]
    fn paths_cannot_postpone_an_overdue_sweep() {
        let mut batch = Batch::default();
        let due = Instant::now();
        batch.add(Poke::Path("src/a.rs".into()));
        assert_eq!(batch.into_scope(due), Scope::Everything);

        let mut batch = Batch::default();
        batch.add(Poke::Path("src/a.rs".into()));
        batch.add(Poke::Path("src/a.rs".into()));
        assert_eq!(
            batch.into_scope(due + TIMING.sweep),
            Scope::Paths(BTreeSet::from(["src/a.rs".into()]))
        );
    }

    #[test]
    fn events_are_filtered_before_sending_relative_paths() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("tree");
        let linked = temp.path().join("linked");
        write(
            &root,
            &[(".gitignore", "out/\n"), (".git/info/exclude", "tmp/\n")],
        );
        let filter = Filter::new(&root, Some(&root.join(".git")));
        assert_eq!(
            filter.poke(&root.join("src/a.rs")),
            Some(Poke::Path("src/a.rs".into()))
        );
        assert_eq!(filter.poke(&root.join("out/debug/a")), None);
        assert_eq!(filter.poke(&root.join("tmp/a")), None);
        assert_eq!(filter.poke(&root.join(".git/HEAD")), Some(Poke::Git));
        assert_eq!(filter.poke(&root.join(".git/index.lock")), None);
        assert_eq!(filter.poke(&root), Some(Poke::Rescan));
        assert_eq!(filter.poke(&linked), Some(Poke::Rescan));

        let filter = Filter::new(&root, Some(&linked));
        assert_eq!(filter.poke(&linked.join("index")), Some(Poke::Git));
        assert_eq!(filter.poke(&linked.join("logs/HEAD")), None);
        assert_eq!(filter.poke(&root.join(".git")), None);
        assert_eq!(
            filter.poke(&root.join("src/.git/index")),
            Some(Poke::Path("src/.git/index".into()))
        );
    }

    #[test]
    fn relative_paths_use_forward_slashes() {
        let root = Path::new("base").join("repo");
        assert_eq!(
            relative(&root, &root.join("src").join("a.rs")).as_deref(),
            Some("src/a.rs")
        );
        assert_eq!(relative(&root, &root).as_deref(), Some(""));
        assert_eq!(relative(&root, Path::new("base/repository/a")), None);
        if cfg!(windows) {
            assert_eq!(
                relative(Path::new(r"C:\Repo"), Path::new(r"c:\repo\A.rs")).as_deref(),
                Some("A.rs")
            );
        }
    }
}

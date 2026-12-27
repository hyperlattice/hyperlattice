//! The daemon's main loop. It is the only writer: everything that changes durable state
//! passes through here in order.

use crate::attribution::{Evidence, attribute};
use crate::git;
use crate::log::note;
use crate::observer::{Observer, Report};
use crate::settings::Settings;
use crate::store::Store;
use crate::watcher::{Outcome, Timing, Watcher, relative};
use chrono::{DateTime, Duration, Utc};
use hl_core::paths::identity_text;
use hl_core::{
    Author, Event, EventBody, LoopOp, MachineId, ProviderId, SessionId, Thread, ThreadState, Tool,
    Worktree, WorktreeId,
};
use hl_engine::history::activity::{Access, Activity, Follower, session_origin, subagent_logs};
use hl_engine::history::{Found, Source, Stores};
use rusqlite::ErrorCode;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Instant, SystemTime};
use tokio::sync::oneshot;

/// A turn with no log activity for this long is over, whatever its log says. Agents can
/// crash or be closed without writing an ending.
const TURN_TIMEOUT: Duration = Duration::minutes(30);
/// How long a change waits for evidence that names its author with more certainty.
const SETTLE_WINDOW: Duration = Duration::hours(2);
/// The interface lists sessions this old, though only those in the watched hours are followed.
const LISTED: Duration = Duration::days(7);
/// Bound work per tick. The batch shares one commit.
const LISTED_AT_ONCE: usize = 20;
const MAX_WORKTREES: usize = 32;
const TICK: std::time::Duration = std::time::Duration::from_secs(1);
const PRUNE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(600);
/// A busy T3 Code changes its database all the time, and opening it takes over 20 ms.
const HOST_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Default)]
pub struct Notes {
    pub goal: Option<String>,
    pub plan: Vec<String>,
    pub reads: Vec<(PathBuf, DateTime<Utc>)>,
}
pub enum Message {
    Notes(oneshot::Sender<HashMap<SessionId, Notes>>),
    /// Where a thread's session log is.
    Source(SessionId, oneshot::Sender<Option<Source>>),
    Observed(WorktreeId, Outcome),
    Found {
        found: Vec<Found>,
        folders: BTreeSet<PathBuf>,
    },
    /// A session store changed on disk.
    Log(PathBuf),
    Settings(Box<Settings>),
    /// Logs events from another part of the daemon and answers with what was logged.
    Record(Vec<EventBody>, oneshot::Sender<Vec<Event>>),
    /// Stores loop operations made on other machines and answers with the new ones.
    Import(Vec<LoopOp>, oneshot::Sender<Vec<LoopOp>>),
    /// The threads that wait for a person, as seen in their terminals.
    Blocked(BTreeSet<SessionId>),
    Stop,
}

pub struct Options {
    /// Where the session scan keeps its cache.
    pub cache: PathBuf,
    pub settings: Settings,
    pub stores: Box<dyn Fn() -> Stores + Send>,
}

#[derive(Clone, Copy)]
struct Turn {
    started: DateTime<Utc>,
    ended: Option<DateTime<Utc>>,
}

struct Track {
    thread: Thread,
    cwd: PathBuf,
    followers: Vec<Follower>,
    turns: Vec<Turn>,
    active: DateTime<Utc>,
    /// Its terminal shows a question for a person.
    blocked: bool,
    /// T3 Code runs it, whatever its log says.
    hosted: bool,
    /// Set when the stored thread is out of date even if its log has nothing new.
    stale: bool,
}

impl Track {
    /// Whether the thread was in a turn at `at`.
    fn working_at(&self, at: DateTime<Utc>) -> bool {
        let slack = Duration::seconds(2);
        self.turns.iter().any(|turn| {
            at >= turn.started - slack
                && at <= turn.ended.unwrap_or(self.active + TURN_TIMEOUT) + slack
        })
    }

    fn state(&self, now: DateTime<Utc>) -> ThreadState {
        let open = self.turns.last().is_some_and(|turn| turn.ended.is_none());
        if self.hosted || (open && now - self.active < TURN_TIMEOUT) {
            if self.blocked {
                ThreadState::Blocked
            } else {
                ThreadState::Working
            }
        } else {
            ThreadState::Idle
        }
    }
}

struct Unsettled {
    seq: u64,
    worktree: WorktreeId,
    path: String,
    at: DateTime<Utc>,
    author: Author,
}

struct Watched {
    root: PathBuf,
    used: DateTime<Utc>,
    /// The last problem reported, so that it is logged once and not at every look.
    problem: Option<String>,
    _watcher: Watcher,
}

pub struct Core {
    store: Store,
    machine: MachineId,
    settings: Settings,
    threads: HashMap<SessionId, Track>,
    /// The session logs of all threads, including those too old to watch.
    sources: HashMap<SessionId, Source>,
    /// Sessions too old to watch that still have to be stored, newest last.
    older: Vec<Found>,
    /// When the ones that were stored had last changed.
    listed: HashMap<SessionId, DateTime<Utc>>,
    watched: HashMap<WorktreeId, Watched>,
    evidence: Vec<Evidence>,
    unsettled: Vec<Unsettled>,
    messages: Sender<Message>,
    scan: Sender<()>,
    latest: tokio::sync::watch::Sender<u64>,
    log_watch: Option<LogWatch>,
    host: Host,
}

/// Runs until told to stop. An error means the log can no longer be written, so the process
/// should end and pick up from its last committed state.
pub fn run(
    mut store: Store,
    options: Options,
    messages: Sender<Message>,
    incoming: Receiver<Message>,
    latest: tokio::sync::watch::Sender<u64>,
) -> Result<(), String> {
    // The list may have grown while the daemon was not running.
    store
        .purge(&options.settings.deny_list()?)
        .map_err(storage)?;
    let scan = start_scanner(&options.settings, options.cache, options.stores, &messages)?;
    let unsettled = store
        .unsettled(Utc::now() - SETTLE_WINDOW)
        .map_err(storage)?
        .into_iter()
        .map(|change| Unsettled {
            seq: change.seq,
            worktree: change.worktree,
            path: change.path,
            at: change.at,
            author: change.author,
        })
        .collect();
    let mut core = Core {
        machine: store.machine_id().map_err(storage)?,
        store,
        settings: options.settings,
        threads: HashMap::new(),
        sources: HashMap::new(),
        older: Vec::new(),
        listed: HashMap::new(),
        watched: HashMap::new(),
        evidence: Vec::new(),
        unsettled,
        messages,
        scan,
        latest,
        log_watch: None,
        host: Host::new(crate::chat::t3_home().map(|home| home.join("userdata/statev2.sqlite"))),
    };
    core.restore_threads()?;
    core.publish()?;
    core.serve(&incoming)
}

fn storage(error: rusqlite::Error) -> String {
    format!("event log: {error}")
}

impl Core {
    fn serve(&mut self, incoming: &Receiver<Message>) -> Result<(), String> {
        let mut pruned = Instant::now();
        let mut ticked = Instant::now();
        // Core owns the only writer, so an unchanged count means latest cannot have moved.
        let mut published_changes = self.store.total_changes();
        loop {
            let mut next = match incoming.recv_timeout(TICK) {
                Ok(message) => Some(message),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            };
            // An agent writes many log lines at once. Read each log once per batch.
            let mut logs = BTreeSet::new();
            while let Some(message) = next {
                match message {
                    Message::Observed(worktree, outcome) => self.observed(worktree, outcome)?,
                    Message::Found { found, folders } => self.found(found, folders)?,
                    Message::Log(path) => {
                        logs.insert(path);
                    }
                    Message::Settings(settings) => self.apply(*settings)?,
                    // Whoever asked may have gone away since.
                    Message::Record(bodies, reply) => {
                        let _ = reply.send(self.store.record(bodies).map_err(storage)?);
                    }
                    Message::Import(ops, reply) => {
                        let _ = reply.send(self.store.import_ops(ops).map_err(storage)?);
                    }
                    Message::Blocked(threads) => self.set_blocked(&threads)?,
                    Message::Source(id, reply) => {
                        let _ = reply.send(self.sources.get(&id).cloned());
                    }
                    Message::Notes(reply) => {
                        let _ = reply.send(
                            self.threads
                                .iter()
                                .filter_map(|(id, t)| {
                                    let main = t.followers.first()?;
                                    Some((
                                        *id,
                                        Notes {
                                            goal: main.goal.clone(),
                                            plan: main.plan.clone(),
                                            reads: t
                                                .followers
                                                .iter()
                                                .flat_map(|f| f.reads.iter())
                                                .map(|(p, at)| (p.clone(), *at))
                                                .collect(),
                                        },
                                    ))
                                })
                                .collect(),
                        );
                    }
                    Message::Stop => return Ok(()),
                }
                next = incoming.try_recv().ok();
            }
            self.logs_changed(&logs)?;
            if ticked.elapsed() >= TICK {
                ticked = Instant::now();
                self.tick()?;
            }
            if pruned.elapsed() >= PRUNE_INTERVAL {
                pruned = Instant::now();
                let dropped = self.store.prune().map_err(storage)?;
                if dropped > 0 {
                    note(format!(
                        "dropped {dropped} old events to stay under the size limit"
                    ));
                }
            }
            let changes = self.store.total_changes();
            if changes != published_changes {
                self.publish()?;
                published_changes = changes;
            }
        }
    }

    fn publish(&self) -> Result<(), String> {
        let latest = self.store.latest().map_err(storage)?;
        self.latest.send_if_modified(|known| {
            let moved = *known != latest;
            *known = latest;
            moved
        });
        Ok(())
    }

    fn window(&self) -> DateTime<Utc> {
        Utc::now() - Duration::hours(self.settings.watch_hours.into())
    }

    fn tick(&mut self) -> Result<(), String> {
        let now = Utc::now();
        // File events for logs can be dropped, so threads that may be writing are also polled.
        let live: Vec<SessionId> = self
            .threads
            .iter()
            .filter(|(_, track)| {
                // Includes a thread whose turn just timed out, so that it is saved as idle.
                track.state(now) != ThreadState::Idle || track.thread.state != ThreadState::Idle
            })
            .map(|(id, _)| *id)
            .collect();
        for id in live {
            self.poll(id)?;
        }
        self.apply_hosted_runs()?;
        self.list_older()?;
        let oldest = now - SETTLE_WINDOW;
        self.unsettled.retain(|change| change.at >= oldest);
        self.evidence
            .retain(|entry| entry.finished.is_none_or(|finished| finished >= oldest));
        Ok(())
    }

    /// Threads from before a restart are idle until their log says otherwise.
    fn restore_threads(&mut self) -> Result<(), String> {
        let mut active = self.store.active_threads().map_err(storage)?;
        for thread in &mut active {
            thread.state = ThreadState::Idle;
        }
        self.store.save_threads(&active).map_err(storage)
    }

    /// Stores a few of the sessions that are too old to watch, so that they can be listed.
    fn list_older(&mut self) -> Result<(), String> {
        if self.older.is_empty() {
            return Ok(());
        }
        let mut changes = Vec::new();
        let mut children = None;
        for _ in 0..LISTED_AT_ONCE {
            let Some(found) = self.older.pop() else { break };
            let id = found.session_id();
            // Someone may have gone on with it since.
            if self.threads.contains_key(&id) {
                continue;
            }
            self.listed.insert(id, found.updated_at);
            let thread = match self.store.thread(id).map_err(storage)? {
                Some(old) if old.updated_at >= found.updated_at => continue,
                Some(old) => Thread {
                    title: found.title,
                    updated_at: found.updated_at,
                    ..old
                },
                None => thread(self.machine, &found, &mut children),
            };
            changes.push(thread);
        }
        self.store.save_threads(&changes).map_err(storage)
    }

    fn set_blocked(&mut self, blocked: &BTreeSet<SessionId>) -> Result<(), String> {
        let mut changed = Vec::new();
        for (id, track) in &mut self.threads {
            if track.blocked != blocked.contains(id) {
                track.blocked = !track.blocked;
                changed.push(*id);
            }
        }
        for id in changed {
            self.poll(id)?;
        }
        Ok(())
    }

    fn found(&mut self, found: Vec<Found>, folders: BTreeSet<PathBuf>) -> Result<(), String> {
        if self
            .log_watch
            .as_ref()
            .is_none_or(|watch| watch.folders != folders)
        {
            self.log_watch = LogWatch::start(folders, &self.messages);
            // Sessions may have started between the scan and now.
            let _ = self.scan.send(());
        }
        let window = self.window();
        let mut seen = HashSet::new();
        self.sources = found
            .iter()
            .map(|found| (found.session_id(), found.source.clone()))
            .collect();
        let listed = Utc::now() - LISTED;
        self.older = found
            .iter()
            .filter(|found| (listed..window).contains(&found.updated_at))
            .filter(|found| self.listed.get(&found.session_id()) != Some(&found.updated_at))
            .cloned()
            .collect();
        self.older.sort_by_key(|found| found.updated_at);
        let mut children = None;
        for found in found {
            if found.updated_at < window {
                continue;
            }
            let id = found.session_id();
            seen.insert(id);
            if let Some(track) = self.threads.get_mut(&id) {
                track.stale |= track.thread.title != found.title;
                track.thread.title = found.title;
                track.thread.updated_at = track.thread.updated_at.max(found.updated_at);
            } else {
                let thread = thread(self.machine, &found, &mut children);
                let follower = self.follower(found.source, found.cwd.clone())?;
                self.threads.insert(
                    id,
                    Track {
                        thread,
                        cwd: found.cwd.clone(),
                        blocked: false,
                        hosted: false,
                        followers: vec![follower],
                        turns: Vec::new(),
                        active: found.updated_at,
                        stale: true,
                    },
                );
            }
            self.poll(id)?;
        }
        self.threads.retain(|id, _| seen.contains(id));
        self.apply_hosted_runs()?;
        let used: HashSet<WorktreeId> = self
            .threads
            .values()
            .flat_map(|track| track.thread.worktrees.iter().copied())
            .collect();
        self.watched
            .retain(|id, watched| used.contains(id) || watched.used >= window);
        Ok(())
    }

    /// T3 Code can keep a parent thread running after the first provider log goes idle,
    /// including when the work continues in another agent. The host's run table is the
    /// live state for those parent threads.
    fn apply_hosted_runs(&mut self) -> Result<(), String> {
        self.host.refresh();
        let now = Utc::now();
        for track in self.threads.values_mut() {
            if track.thread.is_subagent {
                continue;
            }
            track.hosted = self.host.running.contains(&track.thread.native_id);
            if track.hosted && now - track.active >= TURN_TIMEOUT {
                // Changes made during a long quiet run still belong to its open turn.
                track.active = now;
            }
            let next = track.state(now);
            if track.thread.state != next {
                track.thread.state = next;
                if next != ThreadState::Idle {
                    track.thread.updated_at = now;
                    track.active = now;
                }
                self.store.save_thread(&track.thread).map_err(storage)?;
            }
        }
        Ok(())
    }

    fn follower(&self, source: Source, cwd: PathBuf) -> Result<Follower, String> {
        let recent = Follower::recent(source.clone(), cwd.clone());
        let stored = self
            .store
            .log_position(&log_key(&source))
            .map_err(storage)?;
        // Evidence lives in memory, so always read some of the log again. Repeats are
        // harmless: they describe the same calls.
        Ok(match stored {
            Some(position) if position < recent.position() => {
                Follower::resume(source, cwd, position)
            }
            _ => recent,
        })
    }

    fn logs_changed(&mut self, logs: &BTreeSet<PathBuf>) -> Result<(), String> {
        for log in logs {
            let changed = identity_text(log);
            let writers: Vec<SessionId> = self
                .threads
                .iter()
                .filter(|(_, track)| {
                    track.followers.iter().any(|follower| {
                        let (Source::Claude(log)
                        | Source::Codex(log)
                        | Source::Pi(log)
                        | Source::Devin { db: log, .. }
                        | Source::Cursor { db: log, .. }) = follower.source();
                        let log = identity_text(log);
                        // Databases write to `-wal` files beside them, and subagents write
                        // into a folder named after the session.
                        changed.starts_with(&log)
                            || log
                                .strip_suffix(".jsonl")
                                .is_some_and(|session| changed.starts_with(session))
                    })
                })
                .map(|(id, _)| *id)
                .collect();
            if writers.is_empty() {
                let _ = self.scan.send(());
            }
            for id in writers {
                self.poll(id)?;
            }
        }
        Ok(())
    }

    /// Reads what a thread has logged since the last poll.
    fn poll(&mut self, id: SessionId) -> Result<(), String> {
        let window = self.window();
        let Some(track) = self.threads.get_mut(&id) else {
            return Ok(());
        };
        let main = track.followers[0].source().clone();
        for log in subagent_logs(&main) {
            let source = Source::Claude(log);
            if !track
                .followers
                .iter()
                .any(|follower| *follower.source() == source)
            {
                let cwd = track.cwd.clone();
                track.followers.push(Follower::recent(source, cwd));
            }
        }
        // Folders the thread touched, and whether it wrote there.
        let mut touched: HashMap<PathBuf, (bool, DateTime<Utc>)> = HashMap::new();
        let mut news = std::mem::take(&mut track.stale);
        let mut positions = Vec::new();
        for (index, follower) in track.followers.iter_mut().enumerate() {
            let before = follower.position();
            let activity = match follower.poll() {
                Ok(activity) => activity,
                // The log was removed or is locked. The next scan sorts it out.
                Err(_) => continue,
            };
            if follower.position() != before {
                positions.push((log_key(follower.source()), follower.position()));
            }
            for entry in activity {
                news = true;
                // Only the main log says when the thread's own turn starts and ends.
                let main = index == 0;
                if track.turns.is_empty() && !matches!(entry, Activity::TurnEnded(_)) {
                    // The turn started before the part of the log that was read.
                    track.turns.push(Turn {
                        started: DateTime::UNIX_EPOCH,
                        ended: None,
                    });
                }
                match entry {
                    Activity::TurnStarted(at) => {
                        track.active = track.active.max(at);
                        if main {
                            finish_calls(&mut self.evidence, id, at);
                            if track.turns.last().is_some_and(|turn| turn.ended.is_some()) {
                                track.turns.push(Turn {
                                    started: at,
                                    ended: None,
                                });
                            }
                        }
                    }
                    Activity::TurnEnded(at) => {
                        track.active = track.active.max(at);
                        if main {
                            finish_calls(&mut self.evidence, id, at);
                            match track.turns.last_mut() {
                                Some(turn) => turn.ended = turn.ended.or(Some(at)),
                                None => track.turns.push(Turn {
                                    started: DateTime::UNIX_EPOCH,
                                    ended: Some(at),
                                }),
                            }
                        }
                    }
                    Activity::Touched(touch) => {
                        let at = touch.finished.unwrap_or(touch.started);
                        track.active = track.active.max(at);
                        if at < window {
                            continue;
                        }
                        let path = resolve(&touch.path);
                        let folder = path.parent().unwrap_or(&path).to_owned();
                        let entry = touched.entry(folder).or_insert((false, at));
                        entry.0 |= touch.access == Access::Write;
                        entry.1 = entry.1.max(at);
                        if touch.access == Access::Read {
                            continue;
                        }
                        self.evidence.push(Evidence {
                            thread: id,
                            call: touch.call,
                            path: identity_text(&path),
                            via: touch.via,
                            started: touch.started,
                            finished: touch.finished,
                        });
                    }
                    Activity::Finished { call, at } => {
                        track.active = track.active.max(at);
                        for entry in &mut self.evidence {
                            if entry.thread == id && entry.call == call {
                                entry.finished.get_or_insert(at);
                            }
                        }
                    }
                }
            }
        }
        // Old turns only matter for changes that are still waiting for an author.
        let oldest = Utc::now() - SETTLE_WINDOW;
        track
            .turns
            .retain(|turn| turn.ended.is_none_or(|ended| ended >= oldest));

        // The positions can wait for news: a restart then reads lines again that say nothing.
        if !news && track.state(Utc::now()) == track.thread.state {
            return Ok(());
        }
        let active = track.active;
        let cwd = resolve(&track.cwd);
        let mut worktrees: Vec<WorktreeId> = self.watch(&cwd, active)?.into_iter().collect();
        // Agents usually read a file before editing it. Watching from then on means the first
        // edit in another worktree is not mistaken for a difference that was already there.
        for (folder, (wrote, at)) in touched {
            let worktree = self.watch(&folder, at)?;
            worktrees.extend(worktree.filter(|_| wrote));
        }
        let Some(track) = self.threads.get_mut(&id) else {
            return Ok(());
        };
        for worktree in worktrees {
            if !track.thread.worktrees.contains(&worktree) {
                track.thread.worktrees.push(worktree);
            }
        }
        track.thread.state = track.state(Utc::now());
        track.thread.updated_at = track.thread.updated_at.max(active);
        self.store
            .save_progress(&track.thread, &positions)
            .map_err(storage)?;
        self.settle()
    }

    /// Makes sure the worktree holding `path`, which was used at `at`, is watched.
    fn watch(&mut self, path: &Path, at: DateTime<Utc>) -> Result<Option<WorktreeId>, String> {
        let known = self
            .watched
            .iter_mut()
            .filter(|(_, watched)| relative(&watched.root, path).is_some())
            .max_by_key(|(_, watched)| watched.root.components().count());
        let root = git::find_worktree(path);
        if let Some((id, watched)) = known
            && root.as_ref().is_none_or(|root| *root == watched.root)
        {
            watched.used = watched.used.max(at);
            return Ok(Some(*id));
        }
        let Some(root) = root.filter(|root| watchable(root)) else {
            return Ok(None);
        };
        let id = WorktreeId::from_u128(git::id(&format!(
            "worktree:{}:{}",
            self.machine,
            identity_text(&root)
        )));
        if self.settings.paused {
            return Ok(Some(id));
        }
        if self.watched.len() >= MAX_WORKTREES
            && let Some((oldest, used)) = self
                .watched
                .iter()
                .map(|(id, watched)| (*id, watched.used))
                .min_by_key(|(_, used)| *used)
        {
            if used >= at {
                return Ok(Some(id));
            }
            self.watched.remove(&oldest);
        }
        let stored = self.store.observed(id).map_err(storage)?;
        let tracked = match &stored {
            Some(_) => self.store.tracked(id).map_err(storage)?,
            None => HashMap::new(),
        };
        let deny = self.settings.deny_list()?;
        let messages = self.messages.clone();
        let path = root.clone();
        let machine = self.machine;
        let watcher = Watcher::start(
            move || {
                let repo = git::repo(&path);
                match stored {
                    Some(tree) => Observer::resume(path, tree, repo, tracked, deny),
                    None => {
                        let tree = Worktree {
                            id,
                            machine,
                            repo,
                            path: Some(path.clone()),
                            branch: None,
                            head: None,
                        };
                        Observer::new(path, tree, deny)
                    }
                }
            },
            Timing {
                debounce: std::time::Duration::from_millis(self.settings.debounce_ms.into()),
                sweep: std::time::Duration::from_secs(self.settings.sweep_seconds.into()),
            },
            move |id, outcome| {
                let _ = messages.send(Message::Observed(id, outcome));
            },
        )
        .map_err(|error| format!("cannot start a watcher: {error}"))?;
        self.watched.insert(
            id,
            Watched {
                root,
                used: at,
                problem: None,
                _watcher: watcher,
            },
        );
        Ok(Some(id))
    }

    fn observed(&mut self, worktree: WorktreeId, outcome: Outcome) -> Result<(), String> {
        // A watcher that was just dropped can still have a report in the queue. Its stored
        // state is what the next watcher resumes from, so the report must not count.
        let Some(watched) = self.watched.get_mut(&worktree) else {
            return Ok(());
        };
        let problem = match &outcome {
            Outcome::Report(report) if report.skipped > 0 => Some(format!(
                "too many changed files, so {} are not tracked",
                report.skipped
            )),
            Outcome::Failed(error) => Some(error.clone()),
            Outcome::Report(_) | Outcome::Gone => None,
        };
        if problem != watched.problem {
            if let Some(problem) = &problem {
                note(format!("{}: {problem}", watched.root.display()));
            }
            watched.problem = problem;
        }
        match outcome {
            Outcome::Report(report) => self.record(worktree, *report),
            Outcome::Failed(_) => Ok(()),
            Outcome::Gone => {
                self.watched.remove(&worktree);
                Ok(())
            }
        }
    }

    fn record(&mut self, worktree: WorktreeId, mut report: Report) -> Result<(), String> {
        let root = self.watched[&worktree].root.clone();
        if report.files.iter().any(|file| file.change.is_some()) {
            // The log entry for an edit is often written just before the file is.
            let ids: Vec<SessionId> = self.threads.keys().copied().collect();
            for id in ids {
                self.poll(id)?;
            }
        }
        for file in &mut report.files {
            if let Some((at, change)) = &mut file.change {
                change.author = self.author(worktree, &root, &change.path, *at);
            }
        }
        let events = self
            .store
            .observe(worktree, report.moved.as_ref(), &report.files)
            .map_err(storage)?;
        for event in events {
            if let EventBody::Change(change) = event.body
                && !settled(&change.author)
            {
                self.unsettled.push(Unsettled {
                    seq: event.seq,
                    worktree,
                    path: change.path,
                    at: event.at,
                    author: change.author,
                });
            }
        }
        Ok(())
    }

    fn author(&self, worktree: WorktreeId, root: &Path, path: &str, at: DateTime<Utc>) -> Author {
        let active: Vec<SessionId> = self
            .threads
            .iter()
            .filter(|(_, track)| track.thread.worktrees.contains(&worktree) && track.working_at(at))
            .map(|(id, _)| *id)
            .collect();
        attribute(
            &self.evidence,
            &active,
            &identity_text(&root.join(path)),
            at,
        )
    }

    /// Looks again at changes without a certain author, now that there is more evidence.
    fn settle(&mut self) -> Result<(), String> {
        let mut updates = Vec::new();
        let mut end = self.unsettled.len();
        let mut index = 0;
        let mut source = index;
        while index < end {
            let change = &self.unsettled[source];
            let author = match self.watched.get(&change.worktree) {
                Some(watched) => {
                    self.author(change.worktree, &watched.root, &change.path, change.at)
                }
                None => change.author,
            };
            if author.certainty() > change.author.certainty() {
                updates.push((index, change.seq, author));
                if settled(&author) {
                    // Visit the tail entry swap_remove would put here, but leave
                    // the queue untouched until the entire batch commits.
                    end -= 1;
                    source = end;
                    continue;
                }
            }
            index += 1;
            source = index;
        }
        if updates.is_empty() {
            return Ok(());
        }
        self.store
            .attribute_batch(updates.iter().map(|&(_, seq, author)| (seq, author)))
            .map_err(storage)?;
        for (index, _, author) in updates {
            if settled(&author) {
                self.unsettled.swap_remove(index);
            } else {
                self.unsettled[index].author = author;
            }
        }
        Ok(())
    }

    fn apply(&mut self, settings: Settings) -> Result<(), String> {
        let paused = settings.paused && !self.settings.paused;
        let rewatch = settings.deny != self.settings.deny
            || settings.debounce_ms != self.settings.debounce_ms
            || settings.sweep_seconds != self.settings.sweep_seconds;
        if settings.deny != self.settings.deny {
            // A file that became private should not stay readable in the log.
            self.store.purge(&settings.deny_list()?).map_err(storage)?;
        }
        self.settings = settings;
        if paused {
            self.watched.clear();
            // Forget what was last seen, so that resuming does not report what happened
            // during the pause.
            self.store.forget_states().map_err(storage)?;
        } else if rewatch {
            self.watched.clear();
        }
        for track in self.threads.values_mut() {
            track.stale = true;
        }
        let _ = self.scan.send(());
        Ok(())
    }
}

fn settled(author: &Author) -> bool {
    author.certainty() == Some(hl_core::Certainty::Certain)
}

/// Ends calls that never logged a result, such as ones a person interrupted. Otherwise they
/// would claim every later change to the same file.
fn finish_calls(evidence: &mut [Evidence], thread: SessionId, at: DateTime<Utc>) {
    for entry in evidence {
        if entry.thread == thread && entry.started <= at {
            entry.finished.get_or_insert(at);
        }
    }
}

fn log_key(source: &Source) -> String {
    match source {
        Source::Claude(path) | Source::Codex(path) | Source::Pi(path) => identity_text(path),
        Source::Devin { db, id } | Source::Cursor { db, id } => {
            format!("{}#{id}", identity_text(db))
        }
    }
}

fn t3_db() -> Option<rusqlite::Connection> {
    t3_db_at(&crate::chat::t3_home()?.join("userdata/statev2.sqlite")).ok()
}

fn t3_db_at(path: &Path) -> rusqlite::Result<rusqlite::Connection> {
    let db =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(std::time::Duration::from_millis(50))?;
    Ok(db)
}

/// Delegated tasks can have normal provider logs. Read the host's lineage once per
/// discovery batch, only when a new hosted session appears.
fn hosted_children() -> HashSet<String> {
    fn read() -> Option<HashSet<String>> {
        let db = t3_db()?;
        let mut query = db
            .prepare(
                "SELECT json_extract(p.payload_json, '$.nativeThreadRef.nativeId')
             FROM orchestration_v2_projection_provider_threads p
             JOIN orchestration_v2_projection_threads t USING(thread_id)
             WHERE t.thread_id LIKE 'thread:subagent:%'
                OR json_extract(t.payload_json, '$.lineage.relationshipToParent') = 'subagent'
                OR json_extract(t.payload_json, '$.delegatedFrom') IS NOT NULL",
            )
            .ok()?;
        Some(
            query
                .query_map([], |row| row.get(0))
                .ok()?
                .flatten()
                .collect(),
        )
    }
    read().unwrap_or_default()
}

/// Follows which sessions T3 Code is running.
struct Host {
    database: Option<PathBuf>,
    running: HashSet<String>,
    /// The database just before it was last read. `None` while there is none.
    stamp: Option<Stamp>,
    read: Option<Instant>,
}

impl Host {
    fn new(database: Option<PathBuf>) -> Self {
        Self {
            database,
            running: HashSet::new(),
            stamp: None,
            read: None,
        }
    }

    /// Reads the database again if it changed. A change that comes too soon after the last
    /// read leaves the stamp alone, so that a later call reads it.
    fn refresh(&mut self) {
        let Some(database) = &self.database else {
            return;
        };
        if self.read.is_some_and(|at| at.elapsed() < HOST_INTERVAL) {
            return;
        }
        // Taken before reading, so that a commit in between counts as a change.
        let stamp = Stamp::of(database);
        if stamp == self.stamp {
            return;
        }
        // Opened for each read: on Windows, an open connection stops T3 Code from replacing
        // or deleting its database.
        let found = match &stamp {
            Some(_) => hosted_runs_at(database),
            None => Ok(HashSet::new()),
        };
        self.read = Some(Instant::now());
        self.running = match found {
            Ok(running) => running,
            // Keeps the old stamp, so that a later call tries again.
            Err(error) if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) => return,
            // This version of T3 Code may use other tables.
            Err(_) => HashSet::new(),
        };
        self.stamp = stamp;
    }
}

/// Differs after every commit to a database.
#[derive(PartialEq)]
struct Stamp {
    database: (u64, Option<SystemTime>),
    log: Option<(u64, Option<SystemTime>)>,
    /// The start of the `-shm` file, where each commit in WAL mode raises a counter.
    index: Option<[u8; 48]>,
}

impl Stamp {
    fn of(database: &Path) -> Option<Self> {
        let beside = |suffix: &str| {
            let mut path = database.as_os_str().to_owned();
            path.push(suffix);
            PathBuf::from(path)
        };
        let file = |path: &Path| {
            let meta = std::fs::metadata(path).ok()?;
            Some((meta.len(), meta.modified().ok()))
        };
        let index = || {
            // Closing this file on Unix would drop SQLite's locks in this process. Times are
            // exact there.
            if !cfg!(windows) {
                return None;
            }
            let mut start = [0; 48];
            let mut file = std::fs::File::open(beside("-shm")).ok()?;
            file.read_exact(&mut start).ok()?;
            Some(start)
        };
        Some(Self {
            database: file(database)?,
            log: file(&beside("-wal")),
            index: index(),
        })
    }
}

/// Provider session IDs of parent T3 Code threads whose host still has a run in progress.
fn hosted_runs_at(path: &Path) -> rusqlite::Result<HashSet<String>> {
    let db = t3_db_at(path)?;
    let mut query = db.prepare(
        "SELECT json_extract(p.payload_json, '$.nativeThreadRef.nativeId')
         FROM orchestration_v2_projection_runs r
         JOIN orchestration_v2_projection_threads t ON t.thread_id = r.thread_id
         JOIN orchestration_v2_projection_provider_threads p ON p.thread_id = r.thread_id
         WHERE r.status = 'running'
           AND t.thread_id NOT LIKE 'thread:subagent:%'
           AND IFNULL(json_extract(t.payload_json, '$.lineage.relationshipToParent'), '') != 'subagent'
           AND json_extract(t.payload_json, '$.delegatedFrom') IS NULL",
    )?;
    let ids = query.query_map([], |row| row.get::<_, Option<String>>(0))?;
    Ok(ids
        .flatten()
        .flatten()
        .filter(|id| !id.is_empty())
        .collect())
}

/// A session as a thread that rests. `children` are read when they are first needed.
fn thread(machine: MachineId, found: &Found, children: &mut Option<HashSet<String>>) -> Thread {
    let origin = session_origin(&found.source);
    let (tool, agent) = tool(found, origin.program);
    let is_subagent = origin.is_subagent
        || (tool == Tool::T3Code
            && children
                .get_or_insert_with(hosted_children)
                .contains(&found.native_id));
    Thread {
        id: found.session_id(),
        machine,
        tool,
        agent,
        native_id: found.native_id.clone(),
        is_subagent,
        title: found.title.clone(),
        state: ThreadState::Idle,
        cwd: Some(found.cwd.clone()),
        worktrees: Vec::new(),
        updated_at: found.updated_at,
    }
}

/// The tool a session belongs to, and the agent inside it if that is another one.
fn tool(found: &Found, program: Option<String>) -> (Tool, Option<Tool>) {
    let agent = match found.account.provider {
        ProviderId::Claude => Tool::ClaudeCode,
        ProviderId::Codex => Tool::Codex,
        ProviderId::Cursor => Tool::Cursor,
        ProviderId::Devin => Tool::Devin,
        ProviderId::Pi => Tool::Pi,
    };
    let hosted = program.is_some_and(|origin| {
        origin
            .to_ascii_lowercase()
            .replace(['-', '_', ' '], "")
            .starts_with("t3code")
    });
    if hosted {
        (Tool::T3Code, Some(agent))
    } else {
        (agent, None)
    }
}

/// A home folder kept in Git would put every program's files in the log.
fn watchable(root: &Path) -> bool {
    root.parent().is_some()
        && hl_engine::home_dir().is_none_or(|home| identity_text(&home) != identity_text(root))
}

/// Spells a path the way the file system does. Logs may use links, short names, or `..`.
pub fn resolve(path: &Path) -> PathBuf {
    let mut missing = Vec::new();
    for ancestor in path.ancestors() {
        if let Ok(real) = std::fs::canonicalize(ancestor) {
            let mut real = plain(real);
            real.extend(missing.iter().rev());
            return real;
        }
        if let Some(name) = ancestor.file_name() {
            missing.push(name.to_owned());
        }
    }
    path.to_owned()
}

/// Drops the `\\?\` prefix that Windows adds and Git does not understand.
fn plain(path: PathBuf) -> PathBuf {
    if cfg!(windows)
        && let Some(text) = path.to_str()
        && let Some(rest) = text.strip_prefix(r"\\?\")
        && !rest.starts_with("UNC\\")
    {
        return rest.into();
    }
    path
}

fn start_scanner(
    settings: &Settings,
    cache: PathBuf,
    stores: Box<dyn Fn() -> Stores + Send>,
    messages: &Sender<Message>,
) -> Result<Sender<()>, String> {
    let (scan, requests) = channel::<()>();
    let interval = std::time::Duration::from_secs(settings.scan_seconds.into());
    let messages = messages.clone();
    std::thread::Builder::new()
        .name("scan".into())
        .spawn(move || {
            loop {
                let stores = stores();
                let folders = log_folders(&stores);
                let found = hl_engine::history::scan_cached(&stores, &cache);
                if messages.send(Message::Found { found, folders }).is_err() {
                    return;
                }
                match requests.recv_timeout(interval) {
                    Ok(()) => {
                        // New sessions write several files at once.
                        std::thread::sleep(std::time::Duration::from_millis(200));
                        while requests.try_recv().is_ok() {}
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        })
        .map_err(|error| format!("cannot start the session scan: {error}"))?;
    Ok(scan)
}

/// Wakes the core when a session log is written, so a thread's state and evidence are fresh.
struct LogWatch {
    folders: BTreeSet<PathBuf>,
    _watcher: notify::RecommendedWatcher,
}

impl LogWatch {
    fn start(folders: BTreeSet<PathBuf>, messages: &Sender<Message>) -> Option<Self> {
        use notify::{EventKind, RecursiveMode, Watcher as _};
        let messages = messages.clone();
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                let Ok(event) = event else { return };
                if matches!(event.kind, EventKind::Access(_)) {
                    return;
                }
                for path in event.paths {
                    let name = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("");
                    if name.ends_with(".jsonl")
                        || name.ends_with(".db")
                        || name.ends_with(".db-wal")
                    {
                        let _ = messages.send(Message::Log(path));
                    }
                }
            })
            .ok()?;
        for folder in &folders {
            if let Err(error) = watcher.watch(folder, RecursiveMode::Recursive) {
                note(format!("{}: {error}", folder.display()));
            }
        }
        Some(Self {
            folders,
            _watcher: watcher,
        })
    }
}

/// The folders where each tool writes its sessions.
fn log_folders(stores: &Stores) -> BTreeSet<PathBuf> {
    let claude = stores.claude.iter().map(|(_, home)| home.join("projects"));
    let codex = stores.codex.iter().map(|(_, home)| home.join("sessions"));
    let devin = stores
        .devin
        .iter()
        .filter_map(|(_, db)| db.parent().map(Path::to_owned));
    let cursor = stores.cursor.iter().map(|(_, folder)| folder.clone());
    claude
        .chain(codex)
        .chain(devin)
        .chain(cursor)
        .chain(stores.pi.iter().map(|(_, folder)| folder.clone()))
        .filter(|folder| folder.is_dir())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The connection stays open, as T3 Code's does.
    fn write_host(path: &Path) -> rusqlite::Connection {
        let db = rusqlite::Connection::open(path).unwrap();
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        db.execute_batch(
            "CREATE TABLE orchestration_v2_projection_runs (
                thread_id TEXT, status TEXT
             );
             CREATE TABLE orchestration_v2_projection_threads (
                thread_id TEXT, payload_json TEXT
             );
             CREATE TABLE orchestration_v2_projection_provider_threads (
                thread_id TEXT, payload_json TEXT
             );
             INSERT INTO orchestration_v2_projection_threads VALUES
               ('parent', '{\"title\":\"Live parent\",\"worktreePath\":\"C:/work\",\"lineage\":{\"relationshipToParent\":null}}'),
               ('child', '{\"title\":\"Delegated\",\"lineage\":{\"relationshipToParent\":\"subagent\"}}');
             INSERT INTO orchestration_v2_projection_runs VALUES
               ('parent', 'running'),
               ('child', 'running'),
               ('idle', 'completed');
             INSERT INTO orchestration_v2_projection_provider_threads VALUES
               ('parent', '{\"nativeThreadRef\":{\"nativeId\":\"codex-1\"},\"driver\":\"codex\",\"status\":\"idle\"}'),
               ('parent', '{\"nativeThreadRef\":{\"nativeId\":\"agent-2\"},\"driver\":\"cursor\",\"status\":\"active\"}'),
               ('child', '{\"nativeThreadRef\":{\"nativeId\":\"child-1\"},\"driver\":\"codex\",\"status\":\"active\"}');",
        )
        .unwrap();
        db
    }

    fn finish_runs(db: &rusqlite::Connection) {
        db.execute(
            "UPDATE orchestration_v2_projection_runs SET status = 'completed'",
            [],
        )
        .unwrap();
    }

    #[test]
    fn hosted_runs_keep_parent_provider_sessions_and_drop_subagents() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("statev2.sqlite");
        let _db = write_host(&path);
        let runs = hosted_runs_at(&path).unwrap();
        assert_eq!(runs, HashSet::from(["agent-2".into(), "codex-1".into()]));
    }

    #[test]
    fn the_host_is_read_again_only_after_a_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("statev2.sqlite");
        let db = write_host(&path);
        let mut host = Host::new(Some(path));
        host.refresh();
        assert_eq!(host.running.len(), 2);

        // Another read would replace this mark.
        let mark = HashSet::from(["mark".to_owned()]);
        host.running = mark.clone();
        host.read = None;
        host.refresh();
        assert_eq!(host.running, mark);

        // The end of a run comes right after a read, and nothing changes after it.
        finish_runs(&db);
        host.read = Some(Instant::now());
        host.refresh();
        assert_eq!(host.running, mark);
        host.read = None;
        host.refresh();
        assert!(host.running.is_empty());
    }

    #[test]
    fn a_host_can_lose_or_replace_its_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("statev2.sqlite");
        let mut host = Host::new(Some(path.clone()));
        host.refresh();
        assert!(host.running.is_empty());
        for _ in 0..2 {
            let db = write_host(&path);
            host.read = None;
            host.refresh();
            assert_eq!(host.running.len(), 2);
            drop(db);
            // Windows refuses this while the daemon has the file open.
            std::fs::remove_file(&path).unwrap();
            host.read = None;
            host.refresh();
            assert!(host.running.is_empty());
        }
    }

    #[test]
    fn a_locked_host_keeps_its_last_answer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("statev2.sqlite");
        let db = write_host(&path);
        db.pragma_update(None, "journal_mode", "DELETE").unwrap();
        let mut host = Host::new(Some(path));
        host.refresh();
        assert_eq!(host.running.len(), 2);
        finish_runs(&db);
        db.execute_batch("BEGIN EXCLUSIVE").unwrap();
        // A coarse clock can give both writes the same time.
        host.stamp = None;
        host.read = None;
        host.refresh();
        assert_eq!(host.running.len(), 2);
        db.execute_batch("COMMIT").unwrap();
        host.read = None;
        host.refresh();
        assert!(host.running.is_empty());
    }

    #[test]
    fn a_hosted_parent_stays_working_without_new_events() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("statev2.sqlite");
        let db = write_host(&path);
        let log = dir.path().join("rollout-1.jsonl");
        let now = Utc::now();
        std::fs::write(
            &log,
            format!(
                "{{\"timestamp\":\"{}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\"}}}}\n",
                now.to_rfc3339()
            ),
        )
        .unwrap();
        let store = Store::open(Path::new(":memory:"), u64::MAX).unwrap();
        let (messages, _incoming) = channel();
        let (scan, _requests) = channel();
        let mut core = Core {
            machine: store.machine_id().unwrap(),
            store,
            settings: Settings::default(),
            threads: HashMap::new(),
            sources: HashMap::new(),
            older: Vec::new(),
            listed: HashMap::new(),
            watched: HashMap::new(),
            evidence: Vec::new(),
            unsettled: Vec::new(),
            messages,
            scan,
            latest: tokio::sync::watch::channel(0).0,
            log_watch: None,
            host: Host::new(Some(path)),
        };
        let id = SessionId::from_u128(1);
        let cwd = dir.path().to_owned();
        let thread = Thread {
            id,
            machine: core.machine,
            tool: Tool::T3Code,
            agent: Some(Tool::Codex),
            native_id: "codex-1".into(),
            is_subagent: false,
            title: "Fix".into(),
            state: ThreadState::Idle,
            cwd: Some(cwd.clone()),
            worktrees: Vec::new(),
            updated_at: now,
        };
        core.threads.insert(
            id,
            Track {
                thread,
                followers: vec![Follower::recent(Source::Codex(log), cwd.clone())],
                cwd,
                turns: Vec::new(),
                active: now,
                blocked: false,
                hosted: false,
                stale: true,
            },
        );
        let state = |core: &Core| core.store.thread(id).unwrap().unwrap().state;

        // The log says the turn is over, but T3 Code still runs the thread.
        core.tick().unwrap();
        core.tick().unwrap();
        assert_eq!(state(&core), ThreadState::Working);
        let seq = core.store.latest().unwrap();
        core.tick().unwrap();
        core.tick().unwrap();
        assert_eq!(state(&core), ThreadState::Working);
        assert_eq!(core.store.latest().unwrap(), seq);

        finish_runs(&db);
        core.host.read = None;
        core.tick().unwrap();
        assert_eq!(state(&core), ThreadState::Idle);
    }
}

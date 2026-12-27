//! Decides what a paired machine may see, and strips everything else.
//!
//! Everything a peer gets passes through `Sight`, which is built from the settings as they
//! are at that moment. Whatever a peer may not see gets the same answer as something that
//! does not exist, so that asking does not reveal it.

use crate::git;
use crate::loops;
use crate::observer::behind_link;
use crate::policy::{BUILT_IN, DenyList, is_plain_path};
use crate::protocol::{Base, Call, ChangeQuery, ChatItem, Diff, Message, Revision, Status};
use crate::query;
use crate::server::{Shared, cursor, json};
use crate::settings::{Settings, Sharing};
use crate::store::Store;
use hl_core::{
    Author, Body, Event, EventBody, FileChange, Hunk, LoopAction, LoopOp, MachineId, RepoId,
    SessionId, Thread, ToolKind, Worktree, WorktreeId,
};
use regex::{Captures, Regex};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

/// Keeps one reply well under what a peer accepts.
const MAX_REPLY_BYTES: usize = 8 * 1024 * 1024;
const NO_TREE: &str = "this worktree is not known";
const NO_THREAD: &str = "this thread is not known";
const NO_CHANGE: &str = "this change is not in the log";

/// Reuse the same filtering as reconnects, including per-peer loop membership.
pub fn digest_preview(
    store: &Store,
    shared: &Shared,
    id: hl_core::LoopId,
) -> Result<Value, String> {
    let mut result = Vec::new();
    let ops: Vec<_> = store
        .loop_ops()
        .map_err(storage)?
        .into_iter()
        .filter(|op| {
            op.loop_id == id
                && op.machine == shared.machine
                && matches!(op.action, LoopAction::Digest(_))
                && hl_loop::is_current(op, chrono::Utc::now())
        })
        .collect();
    for peer in crate::peers::machines(shared) {
        if !loops::is_member(shared, peer.id, id) {
            continue;
        }
        let sight = Sight::open(store, shared, peer.id)?;
        let mut latest = BTreeMap::new();
        for op in sight.ops(ops.clone(), |op| sends(shared, peer.id, op))? {
            if let LoopAction::Digest(digest) = op.action {
                latest.insert(digest.thread, digest);
            }
        }
        for digest in latest.into_values() {
            result.push(serde_json::json!({"recipient":peer.name,"digest":digest}));
        }
    }
    Ok(Value::Array(result))
}

/// Answers a call from a paired machine with only what it may see.
pub fn answer(
    store: &Store,
    shared: &Shared,
    peer: MachineId,
    call: Call,
) -> Result<Value, String> {
    let here = |machine: Option<MachineId>| match machine {
        Some(machine) if machine != shared.machine => {
            Err("ask that machine itself; this one only answers for its own files".to_owned())
        }
        _ => Ok(()),
    };
    Ok(match call {
        Call::Status => json(&Status {
            machine: shared.machine(),
            version: env!("CARGO_PKG_VERSION").into(),
            pid: 0,
            paused: shared.settings().paused,
            built_in_deny: BUILT_IN.iter().map(|&entry| entry.into()).collect(),
            cursor: cursor(store)?,
        }),
        Call::Threads => json(&Sight::open(store, shared, peer)?.threads()),
        Call::Worktrees => json(&Sight::for_trees(store, shared, peer)?.worktrees()),
        Call::Changes(query) => {
            here(query.machine)?;
            json(&Sight::open(store, shared, peer)?.changes(query)?)
        }
        Call::Diff {
            machine,
            worktree,
            base,
        } => {
            here(machine)?;
            json(&Sight::open(store, shared, peer)?.diff(worktree, base)?)
        }
        Call::File { machine, change } => {
            here(machine)?;
            json(&Sight::open(store, shared, peer)?.revision(change)?)
        }
        Call::LoopOps => {
            let ops = loops::own_ops(store, shared, peer)?;
            if ops.is_empty() {
                return Ok(Value::Array(Vec::new()));
            }
            let sight = Sight::open(store, shared, peer)?;
            json(&sight.ops(ops, |op| sends(shared, peer, op))?)
        }
        _ => return Err("only the owner of this machine can do that".into()),
    })
}

/// A chat as one guest may read it.
pub(crate) struct OpenChat<'a> {
    sight: Sight<'a>,
    trees: Vec<WorktreeId>,
}

/// `None` unless the owner opened the chat and this peer can also see the thread itself.
pub(crate) fn open_chat<'a>(
    store: &'a Store,
    shared: &Shared,
    peer: MachineId,
    thread: SessionId,
) -> Result<Option<OpenChat<'a>>, String> {
    if !shared.settings().open_chats.contains(&thread) {
        return Ok(None);
    }
    let sight = Sight::for_trees(store, shared, peer)?;
    let trees = store
        .thread(thread)
        .map_err(storage)?
        .and_then(|t| strip_thread(&sight.trees, t))
        .map(|t| t.worktrees);
    Ok(trees.map(|trees| OpenChat { sight, trees }))
}

/// Whether this peer can see a worktree at all.
pub(crate) fn sees(
    store: &Store,
    shared: &Shared,
    peer: MachineId,
    worktree: WorktreeId,
) -> Result<bool, String> {
    let sight = Sight::for_trees(store, shared, peer)?;
    let tree = sight.trees.get(&worktree);
    Ok(tree.is_some_and(|tree| tree.path.is_some()))
}

const HIDDEN_FILE: &str = "a file that isn't shared";

impl OpenChat<'_> {
    /// What tools printed and read is left out, because it can hold any file's contents. So
    /// are the names of files that the sharing rules hide.
    pub fn items(&self, mut items: Vec<ChatItem>, cwd: Option<&Path>) -> Vec<ChatItem> {
        let locate = |path: &str| {
            let path = cwd.unwrap_or(Path::new("")).join(path);
            self.trees.iter().find_map(|tree| {
                let root = self.sight.trees.get(tree)?.path.as_deref()?;
                let inside = path.strip_prefix(root).ok()?.to_str()?;
                Some((*tree, inside.replace('\\', "/")))
            })
        };
        let named: Vec<(WorktreeId, String)> = items
            .iter()
            .flat_map(|item| match item {
                ChatItem::Tool { about, files, .. } => files
                    .iter()
                    .map(|file| file.path.as_str())
                    .chain([about.as_str()])
                    .filter_map(locate)
                    .collect(),
                _ => Vec::new(),
            })
            .collect();
        let allowed = self
            .sight
            .allowed(named.iter().map(|(tree, path)| (*tree, &**path)));
        let shown = |path: &str| {
            locate(path)
                .filter(|file| allowed.contains(file))
                .map(|(_, path)| path)
        };
        for item in &mut items {
            match item {
                ChatItem::User { text, .. }
                | ChatItem::Text { text, .. }
                | ChatItem::Thought { text, .. }
                | ChatItem::Note { text, .. } => *text = prose(text),
                ChatItem::Plan { steps, .. } => {
                    for step in steps {
                        step.content = prose(&step.content);
                    }
                }
                ChatItem::Question { text, detail, .. } => {
                    *text = prose(text);
                    *detail = prose(detail);
                }
                ChatItem::Tool {
                    kind,
                    name,
                    about,
                    output,
                    files,
                    ..
                } => {
                    output.clear();
                    files.retain_mut(|file| {
                        file.hunks.clear();
                        let path = shown(&file.path);
                        path.map(|path| file.path = path).is_some()
                    });
                    *name = prose(name);
                    *about = match kind {
                        ToolKind::Read | ToolKind::Edit | ToolKind::Delete | ToolKind::Move => {
                            shown(about).unwrap_or_else(|| HIDDEN_FILE.into())
                        }
                        _ => prose(about),
                    };
                }
            }
        }
        items
    }
}

/// The messages as this peer may see them, without the ones it may not see at all.
pub fn outgoing(
    store: &Store,
    shared: &Shared,
    peer: MachineId,
    messages: Vec<Message>,
) -> Result<Vec<Message>, String> {
    let sight = Sight::open(store, shared, peer)?;
    sight.messages(messages, |op| sends(shared, peer, op))
}

fn sends(shared: &Shared, peer: MachineId, op: &LoopOp) -> bool {
    op.machine == shared.machine && loops::may_see(shared, peer, op)
}

/// What one peer may see at this moment.
struct Sight<'a> {
    store: &'a Store,
    paused: bool,
    deny: DenyList,
    /// The worktrees shared with it. These still have their paths.
    trees: HashMap<WorktreeId, Worktree>,
    /// The threads in those worktrees, already stripped.
    threads: HashMap<SessionId, Thread>,
}

/// Files that passed every rule.
type Allowed = HashSet<(WorktreeId, String)>;

impl<'a> Sight<'a> {
    fn open(store: &'a Store, shared: &Shared, peer: MachineId) -> Result<Self, String> {
        let mut sight = Self::for_trees(store, shared, peer)?;
        if !sight.trees.is_empty() {
            for thread in store.threads().map_err(storage)? {
                if let Some(thread) = strip_thread(&sight.trees, thread) {
                    sight.threads.insert(thread.id, thread);
                }
            }
        }
        Ok(sight)
    }

    /// Read current sharing rules for each request. Worktree queries and a single
    /// open chat do not need to materialize the machine's entire session history.
    fn for_trees(store: &'a Store, shared: &Shared, peer: MachineId) -> Result<Self, String> {
        Self::new(store, &shared.settings(), |repo| {
            loops::shares_repo(shared, peer, repo)
        })
    }

    fn new(
        store: &'a Store,
        settings: &Settings,
        in_loop: impl Fn(RepoId) -> bool,
    ) -> Result<Self, String> {
        let mut trees = HashMap::new();
        if !settings.paused && !settings.sharing.is_empty() {
            for tree in store.worktrees().map_err(storage)? {
                let shown = match settings.sharing.get(&tree.id).copied().unwrap_or_default() {
                    Sharing::Off => false,
                    Sharing::Loop => in_loop(tree.repo.id),
                    Sharing::Org => true,
                };
                if shown {
                    trees.insert(tree.id, tree);
                }
            }
        }
        Ok(Self {
            store,
            paused: settings.paused,
            deny: settings.deny_list()?,
            trees,
            threads: HashMap::new(),
        })
    }

    fn threads(&self) -> Vec<&Thread> {
        let mut threads: Vec<&Thread> = self.threads.values().collect();
        threads.sort_by_key(|thread| std::cmp::Reverse(thread.updated_at));
        threads
    }

    fn worktrees(&self) -> Vec<Worktree> {
        self.trees.values().cloned().map(strip_worktree).collect()
    }

    /// Asks Git once for each worktree, however many files there are.
    fn allowed<'p>(&self, files: impl IntoIterator<Item = (WorktreeId, &'p str)>) -> Allowed {
        let mut asked: BTreeMap<WorktreeId, BTreeSet<&str>> = BTreeMap::new();
        for (tree, path) in files {
            if self.trees.contains_key(&tree) && is_plain_path(path) && !self.deny.denies(path) {
                asked.entry(tree).or_default().insert(path);
            }
        }
        let mut allowed = HashSet::new();
        for (tree, mut paths) in asked {
            let root = self.trees[&tree].path.as_deref();
            // Nothing more can be checked once the folder is gone.
            if let Some(root) = root.filter(|root| root.is_dir()) {
                paths.retain(|path| {
                    !behind_link(root, path)
                        && match std::fs::symlink_metadata(root.join(path)) {
                            Ok(meta) => meta.is_file(),
                            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
                        }
                });
                let ignored = git::ignored(root, &paths);
                paths.retain(|path| !ignored.contains(path));
            } else {
                continue;
            }
            allowed.extend(paths.into_iter().map(|path| (tree, path.to_owned())));
        }
        allowed
    }

    fn author(&self, author: Author) -> Author {
        match author.thread() {
            Some(thread) if !self.threads.contains_key(&thread) => Author::Unknown,
            _ => author,
        }
    }

    fn change(&self, change: FileChange, allowed: &Allowed) -> Option<FileChange> {
        allowed
            .contains(&(change.worktree, change.path.clone()))
            .then(|| FileChange {
                author: self.author(change.author),
                body: redact_body(change.body),
                ..change
            })
    }

    fn changes(&self, mut query: ChangeQuery) -> Result<Vec<Event>, String> {
        if let Some(thread) = query.around
            && !self.threads.contains_key(&thread)
        {
            return Err(NO_THREAD.into());
        }
        let trees: Vec<WorktreeId> = self.trees.keys().copied().collect();
        loop {
            let found = query::changes_within(self.store, query.clone(), &trees)?;
            let Some(last) = found.last().map(|event| event.seq) else {
                return Ok(Vec::new());
            };
            let shown = self.shorten(self.events(found, |_| false)?);
            if !shown.is_empty() || query.newest {
                return Ok(shown);
            }
            // An empty page would tell the peer that there is nothing after it.
            query.after = last;
        }
    }

    /// Ends a page early when it gets too large. The peer asks for the rest.
    fn shorten(&self, mut events: Vec<Event>) -> Vec<Event> {
        let mut size = 0;
        let end = events.iter().position(|event| {
            if let EventBody::Change(change) = &event.body {
                size += body_size(&change.body);
            }
            size > MAX_REPLY_BYTES
        });
        if let Some(end) = end {
            events.truncate(end.max(1));
        }
        events
    }

    fn diff(&self, worktree: WorktreeId, base: Base) -> Result<Diff, String> {
        if !self.trees.contains_key(&worktree) {
            return Err(NO_TREE.into());
        }
        if base == Base::Branch {
            return Err("only uncommitted changes are shared".into());
        }
        if let Base::Thread(thread) = base
            && !self.threads.contains_key(&thread)
        {
            return Err(NO_THREAD.into());
        }
        let mut diff = query::diff(self.store, worktree, base)?;
        let allowed = self.allowed(diff.files.iter().map(|file| (worktree, &*file.path)));
        diff.files
            .retain(|file| allowed.contains(&(worktree, file.path.clone())));
        for file in &mut diff.files {
            for author in &mut file.authors {
                *author = self.author(*author);
            }
            file.authors.dedup();
            redact_in_place(&mut file.body);
        }
        Ok(diff)
    }

    fn revision(&self, seq: u64) -> Result<Revision, String> {
        let change = self
            .store
            .change_at(seq)
            .map_err(storage)?
            .ok_or(NO_CHANGE)?;
        let file = (change.worktree, change.path);
        if !self.allowed([(file.0, &*file.1)]).contains(&file) {
            return Err(NO_CHANGE.into());
        }
        let mut revision = query::revision(self.store, seq)?;
        for text in [&mut revision.before, &mut revision.after]
            .into_iter()
            .flatten()
        {
            *text = if !text.contains('\n') && is_absolute(text) {
                HIDDEN.into()
            } else {
                redact(text)
            };
        }
        for author in &mut revision.authors {
            *author = self.author(*author);
        }
        Ok(revision)
    }

    fn messages(
        &self,
        messages: Vec<Message>,
        sends: impl Fn(&LoopOp) -> bool,
    ) -> Result<Vec<Message>, String> {
        let mut shown = Vec::new();
        let mut events = Vec::new();
        for message in messages {
            match message {
                Message::Event(event) => events.push(event),
                // Positions in the log say nothing about its contents.
                Message::Reset(cursor) => shown.push(Message::Reset(cursor)),
                _ => {}
            }
        }
        shown.extend(self.events(events, sends)?.into_iter().map(Message::Event));
        Ok(shown)
    }

    fn events(
        &self,
        events: Vec<Event>,
        sends: impl Fn(&LoopOp) -> bool,
    ) -> Result<Vec<Event>, String> {
        if self.paused {
            return Ok(Vec::new());
        }
        // The files that later attributions are about.
        let mut targets = HashMap::new();
        for event in &events {
            if let EventBody::Attribution { change, .. } = &event.body
                && let Some(found) = self.store.change_at(*change).map_err(storage)?
            {
                targets.insert(*change, (found.worktree, found.path));
            }
        }
        let named = events.iter().flat_map(|event| match &event.body {
            EventBody::Change(change) => vec![(change.worktree, &*change.path)],
            EventBody::Loop { op } => self.files_of(op),
            _ => Vec::new(),
        });
        let targeted = targets.values().map(|(tree, path)| (*tree, &**path));
        let allowed = self.allowed(named.chain(targeted));
        Ok(events
            .into_iter()
            .filter_map(|event| {
                let body = match event.body {
                    EventBody::Thread(thread) => {
                        EventBody::Thread(strip_thread(&self.trees, thread)?)
                    }
                    EventBody::Worktree(tree) => {
                        self.trees.get(&tree.id)?;
                        EventBody::Worktree(strip_worktree(tree))
                    }
                    EventBody::Change(change) => EventBody::Change(self.change(change, &allowed)?),
                    EventBody::Attribution { change, author } => {
                        allowed.get(targets.get(&change)?)?;
                        EventBody::Attribution {
                            change,
                            author: self.author(author),
                        }
                    }
                    EventBody::Loop { op } if is_retraction(&op.action) => EventBody::Loop {
                        op: Some(op).filter(&sends)?,
                    },
                    EventBody::Loop { op } => EventBody::Loop {
                        op: self.op(Some(op).filter(&sends)?, &allowed)?,
                    },
                };
                Some(Event { body, ..event })
            })
            .collect())
    }

    fn ops(
        &self,
        ops: Vec<LoopOp>,
        sends: impl Fn(&LoopOp) -> bool,
    ) -> Result<Vec<LoopOp>, String> {
        if self.paused {
            return Ok(Vec::new());
        }
        let allowed = self.allowed(ops.iter().flat_map(|op| self.files_of(op)));
        Ok(ops
            .into_iter()
            .filter(sends)
            .filter_map(|op| self.op(op, &allowed))
            .collect())
    }

    /// The files an operation names. Most name no worktree, so each file is looked up in all
    /// shared worktrees of the thread.
    fn files_of<'o>(&self, op: &'o LoopOp) -> Vec<(WorktreeId, &'o str)> {
        let (thread, paths): (SessionId, Vec<&str>) = match &op.action {
            LoopAction::Footprint(footprint) => {
                return vec![(footprint.worktree, &footprint.path)];
            }
            LoopAction::Digest(digest) => (
                digest.thread,
                digest.files.iter().map(String::as_str).collect(),
            ),
            LoopAction::Presence(presence) => (presence.thread, vec![&presence.path]),
            _ => return Vec::new(),
        };
        let trees = self.threads.get(&thread).map(|thread| &thread.worktrees);
        trees
            .into_iter()
            .flatten()
            .flat_map(|tree| paths.iter().map(|path| (*tree, *path)))
            .collect()
    }

    /// Loops do not widen what a worktree's sharing level allows: whatever a hidden thread
    /// did stays hidden, and so do the files that may not be shown.
    fn op(&self, mut op: LoopOp, allowed: &Allowed) -> Option<LoopOp> {
        let in_all_trees = |thread: &SessionId, path: &str| {
            self.threads.get(thread).is_some_and(|thread| {
                thread
                    .worktrees
                    .iter()
                    .all(|tree| allowed.contains(&(*tree, path.to_owned())))
            })
        };
        match &mut op.action {
            LoopAction::Claim(claim) => {
                self.threads.get(&claim.thread)?;
                claim
                    .globs
                    .retain(|glob| is_plain_path(glob) && !self.deny.denies(glob));
                if claim.globs.is_empty() {
                    return None;
                }
                claim.note = prose(&claim.note);
            }
            LoopAction::Digest(digest) => {
                self.threads.get(&digest.thread)?;
                let thread = digest.thread;
                digest.files.retain(|path| in_all_trees(&thread, path));
                for text in [&mut digest.title, &mut digest.goal]
                    .into_iter()
                    .chain(&mut digest.plan)
                    .chain(&mut digest.summary)
                {
                    *text = prose(text);
                }
            }
            LoopAction::Footprint(footprint) => {
                self.threads.get(&footprint.thread)?;
                allowed.get(&(footprint.worktree, footprint.path.clone()))?;
            }
            LoopAction::Presence(presence) => {
                in_all_trees(&presence.thread, &presence.path).then_some(())?;
            }
            LoopAction::Post(post) => {
                if let Some(thread) = &post.thread {
                    self.threads.get(thread)?;
                }
                post.text = prose(&post.text);
            }
            LoopAction::Create { name, brief, .. } => {
                *name = prose(name);
                *brief = prose(brief);
            }
            LoopAction::Edit { name, brief } => {
                for text in name.iter_mut().chain(brief) {
                    *text = prose(text);
                }
            }
            LoopAction::SetMember { .. }
            | LoopAction::RemoveMember { .. }
            | LoopAction::Release { .. } => {}
        }
        Some(op)
    }
}

/// Whether this only takes back what a thread shared before, without naming a file. It has to
/// reach peers after the thread was hidden from them. `LoopOps` leaves it out: whoever asks
/// for that gets nothing about the thread in the first place.
pub(crate) fn is_retraction(action: &LoopAction) -> bool {
    match action {
        LoopAction::Digest(digest) => {
            digest.title.is_empty()
                && digest.goal.is_empty()
                && digest.plan.is_empty()
                && digest.files.is_empty()
                && digest.summary.is_none()
        }
        LoopAction::Footprint(footprint) => {
            footprint.path.is_empty()
                && footprint.lines.is_empty()
                && footprint.merge_base.is_none()
        }
        _ => false,
    }
}

fn storage(error: rusqlite::Error) -> String {
    format!("event log: {error}")
}

fn strip_thread(trees: &HashMap<WorktreeId, Worktree>, mut thread: Thread) -> Option<Thread> {
    thread.worktrees.retain(|tree| trees.contains_key(tree));
    (!thread.worktrees.is_empty()).then(|| Thread {
        native_id: String::new(),
        cwd: None,
        title: prose(&thread.title),
        ..thread
    })
}

fn strip_worktree(mut tree: Worktree) -> Worktree {
    if tree.repo.remote.is_none() {
        // Without a remote, a project is named after its folder.
        tree.repo.name = "repository without a remote".into();
    }
    Worktree {
        path: None,
        branch: tree.branch.as_deref().map(redact),
        ..tree
    }
}

fn body_size(body: &Body) -> usize {
    match body {
        Body::Hunks(hunks) => hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .map(String::len)
            .sum(),
        Body::Opaque(_) => 0,
    }
}

fn redact_body(mut body: Body) -> Body {
    redact_in_place(&mut body);
    body
}

fn redact_in_place(body: &mut Body) {
    let Body::Hunks(hunks) = body else { return };
    let changes_only = hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .all(|line| !line.starts_with(' ') && is_absolute(line.get(1..).unwrap_or_default()));
    for Hunk { lines, .. } in hunks {
        // The first character of each line is a sign, not part of the file.
        let texts: Vec<&str> = lines
            .iter()
            .map(|line| line.get(1..).unwrap_or_default())
            .collect();
        let clean = redact(&texts.join("\n"));
        for (line, clean) in lines.iter_mut().zip(clean.split('\n')) {
            line.truncate(1);
            // A link is recorded as the path it leads to.
            line.push_str(if changes_only { HIDDEN } else { clean });
        }
    }
}

/// Whether the text starts like a path from the root of a disk or from a home folder.
fn is_absolute(text: &str) -> bool {
    static ABSOLUTE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^(?:[A-Za-z]:[\\/]|\\\\|/|~/)"));
    ABSOLUTE.is_match(text)
}

pub(crate) const HIDDEN: &str = "[redacted]";

/// The patterns are constants, and the tests use every one of them.
fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("a valid pattern")
}

/// Replaces strings that look like secrets. This catches known formats and random-looking
/// values with a telling name, not every secret. The number of lines stays the same, because
/// line numbers and authors refer to them.
pub(crate) fn redact(text: &str) -> String {
    static KNOWN: LazyLock<Regex> = LazyLock::new(|| {
        pattern(concat!(
            r"\b(?:AKIA|ASIA|ABIA|ACCA)[0-9A-Z]{16}\b",
            r"|\bgh[pousr]_[0-9A-Za-z]{30,}",
            r"|\bgithub_pat_[0-9A-Za-z_]{22,}",
            r"|\bgl[a-z]{2,5}-[0-9A-Za-z_.-]{20,}",
            r"|\bxox[a-z]-[0-9A-Za-z-]{10,}",
            r"|\bxapp-[0-9A-Za-z-]{10,}",
            r"|\bhttps://hooks\.slack\.com/[a-z]+/[0-9A-Za-z/_-]{20,}",
            r"|\b[sr]k_(?:live|test)_[0-9A-Za-z]{10,}",
            r"|\bwhsec_[0-9A-Za-z+/=]{20,}",
            r"|\bAIza[0-9A-Za-z_-]{35}",
            r"|\bya29\.[0-9A-Za-z_-]{20,}",
            r"|\bGOCSPX-[0-9A-Za-z_-]{20,}",
            r"|\bsk-(?:ant|proj|svcacct|admin)-[0-9A-Za-z_-]{20,}",
            r"|\bsk-[0-9A-Za-z]{32,}",
            r"|\bnpm_[0-9A-Za-z]{36,}",
            r"|\btskey-[a-z]+-[0-9A-Za-z-]{10,}",
            r"|\beyJ[0-9A-Za-z_-]{10,}\.eyJ[0-9A-Za-z_-]{10,}\.[0-9A-Za-z_-]*",
        ))
    });
    // The value of `password = "..."` and the like, and of an `Authorization` header.
    static NAMED: LazyLock<Regex> = LazyLock::new(|| {
        pattern(concat!(
            r#"(?i)((?:passw(?:or)?d|passphrase|pwd|secret|token|credential|api[_-]?key"#,
            r#"|access[_-]?key|private[_-]?key|encryption[_-]?key|signing[_-]?key)"#,
            r#"[\w-]*\\?["'`]?[ \t]*(?:=>|:=|[:=])[ \t]*\\?["'`]?"#,
            r#"|\b(?:bearer|basic)[ \t]+)"#,
            r#"([^\s"'`,;(){}\[\]<>\\]{16,})"#,
        ))
    });
    // The password in `scheme://user:password@host`.
    static LOGIN: LazyLock<Regex> =
        LazyLock::new(|| pattern(r#"(://[^\s/:@"'`]*:)([^\s/@"'`{}$<>]{3,})@"#));

    let text = redact_key_blocks(text);
    let text = KNOWN.replace_all(&text, HIDDEN);
    let text = NAMED.replace_all(&text, |found: &Captures<'_>| {
        if looks_random(&found[2]) {
            format!("{}{HIDDEN}", &found[1])
        } else {
            found[0].to_owned()
        }
    });
    LOGIN
        .replace_all(&text, format!("${{1}}{HIDDEN}@"))
        .into_owned()
}

/// Like `redact`, for text about files, such as titles. Paths of this machine's folders are
/// also cut down to their last part.
pub(crate) fn prose(text: &str) -> String {
    static FOLDERS: LazyLock<Regex> = LazyLock::new(|| {
        pattern(concat!(
            r#"(?:\b[A-Za-z]:[\\/]|\\\\|~/"#,
            r#"|/(?:home|Users|root|tmp|var|private|mnt|media|opt|srv|Volumes|workspaces?)/)"#,
            r#"[^\s"'`<>|*?:]*"#,
        ))
    });
    FOLDERS
        .replace_all(&redact(text), |found: &Captures<'_>| {
            let path = found[0].trim_end_matches(['/', '\\']);
            let last = path.rsplit(['/', '\\']).next().unwrap_or_default();
            last.to_owned()
        })
        .into_owned()
}

/// Whether a value is more likely generated than a word or an identifier in code.
fn looks_random(value: &str) -> bool {
    let count = |test: fn(&u8) -> bool| value.bytes().filter(test).count();
    if count(u8::is_ascii_digit) < 2 || count(u8::is_ascii_alphabetic) < 2 {
        return false;
    }
    let mut seen: HashMap<u8, f64> = HashMap::new();
    for byte in value.bytes() {
        *seen.entry(byte).or_default() += 1.0;
    }
    let length = value.len() as f64;
    let bits: f64 = seen
        .values()
        .map(|times| -(times / length) * (times / length).log2())
        .sum();
    bits >= 3.0
}

/// Hides private keys that span lines, also when only a part of one is in the text.
fn redact_key_blocks(text: &str) -> String {
    static BEGIN: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----"));
    static END: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----"));
    static HEADER: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"^(?:Proc-Type|DEK-Info|Version|Comment): "));

    // A line of a key may be indented, quoted, or joined to the next with `+` or `\n`.
    let bare = |line: &str| -> String {
        let line = line.trim().trim_end_matches(['+', ',', ';', '\\']).trim();
        let line = line.trim_matches(['"', '\'', '`']);
        line.trim_end_matches("\\n").to_owned()
    };
    let is_key_text = |line: &str| {
        line.bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'='))
    };
    let is_full_key_line = |line: &str| {
        line.len() >= 60
            && is_key_text(line)
            && line.bytes().any(|byte| byte.is_ascii_uppercase())
            && line.bytes().any(|byte| byte.is_ascii_lowercase())
            && line.bytes().any(|byte| byte.is_ascii_digit())
    };

    let mut lines: Vec<String> = Vec::new();
    let mut inside = false;
    let mut public = false;
    for line in text.split('\n') {
        let content = bare(line);
        let begin = BEGIN.find(line);
        let start = begin.map(|found| found.start());
        let end = END
            .find(line)
            .filter(|end| start.is_none_or(|start| end.start() > start));
        if let Some(end) = end {
            if start.is_none() && !inside {
                // The key started above this text. Its last line is often a short one.
                for above in lines.iter_mut().rev() {
                    let content = bare(above);
                    if content.is_empty() || !is_key_text(&content) {
                        break;
                    }
                    *above = HIDDEN.into();
                }
            }
            let before = &line[..start.unwrap_or(0)];
            lines.push(format!("{before}{HIDDEN}{}", &line[end.end()..]));
            inside = false;
        } else if let Some(start) = start {
            lines.push(format!("{}{HIDDEN}", &line[..start]));
            inside = true;
        } else if inside && (is_key_text(&content) || HEADER.is_match(&content)) {
            lines.push(if content.is_empty() {
                line.to_owned()
            } else {
                HIDDEN.into()
            });
        } else {
            // Something else follows, so this was only a mention of a key.
            inside = false;
            if content.starts_with("-----") {
                public = content.starts_with("-----BEGIN ");
            }
            lines.push(if !public && is_full_key_line(&content) {
                HIDDEN.into()
            } else {
                line.to_owned()
            });
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::testing::repository;

    #[test]
    fn a_peer_only_sees_paths_that_still_pass_policy() {
        let temp = tempfile::tempdir().unwrap();
        let root = repository(
            temp.path(),
            &[("src/public", "yes"), (".gitignore", "local-only\n")],
        );
        let mut store = Store::open(&temp.path().join("log.db"), u64::MAX).unwrap();
        let tree = Worktree {
            id: WorktreeId::random(),
            machine: store.machine_id().unwrap(),
            repo: git::repo(&root),
            path: Some(root.clone()),
            head: None,
            branch: None,
        };
        store.observe(tree.id, Some(&tree), &[]).unwrap();
        let mut settings = Settings::default();
        let paths = [
            "../outside",
            "src/../../outside",
            ".env.local",
            "keys/test.pem",
            "secrets/account",
            "src/public",
            "local-only",
            "private.txt",
            "link/escape",
            "link",
        ];
        let requested = || paths.map(|path| (tree.id, path));
        #[cfg(unix)]
        std::os::unix::fs::symlink(temp.path(), root.join("link")).unwrap();
        #[cfg(not(unix))]
        std::fs::create_dir(root.join("link")).unwrap();
        let hidden = Sight::new(&store, &settings, |_| true).unwrap();
        assert!(hidden.allowed(requested()).is_empty());
        assert!(hidden.diff(tree.id, Base::Head).is_err());
        settings.sharing.insert(tree.id, Sharing::Loop);
        settings.deny.push("private.txt".into());
        assert!(
            Sight::new(&store, &settings, |_| false)
                .unwrap()
                .worktrees()
                .is_empty()
        );
        let shown = Sight::new(&store, &settings, |repo| repo == tree.repo.id).unwrap();
        assert!(shown.worktrees()[0].path.is_none());
        let allowed = shown.allowed(requested());
        assert!(allowed.contains(&(tree.id, "src/public".to_string())));
        for (_, path) in allowed {
            assert!(path == "src/public" || (cfg!(not(unix)) && path == "link/escape"));
        }
        settings.paused = true;
        assert!(
            Sight::new(&store, &settings, |_| true)
                .unwrap()
                .allowed(requested())
                .is_empty()
        );
    }

    #[test]
    fn redaction_preserves_line_numbers_and_removes_credentials() {
        let token = format!("ghp_{}", "a".repeat(38));
        let text = format!("first\n{token}\nlast");
        assert_eq!(redact(&text), "first\n[redacted]\nlast");
        assert!(!prose("read /home/ana/private/file.txt").contains("/home/ana"));
    }
}

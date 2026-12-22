//! Answers questions about the recorded history.

use crate::diff::{Content, carry_labels, compare};
use crate::git;
use crate::protocol::{Base, ChangeQuery, Diff, FileDiff, Revision};
use crate::store::{ChangeFilter, Store};
use hl_core::{Author, Body, Event, EventBody, FileChange, Opaque, WorktreeId};
use std::collections::{BTreeMap, HashMap};

/// Changes to one file that are replayed to find out who wrote each line.
const MAX_REPLAY: usize = 1000;
const MAX_CHANGES: usize = 1000;
/// Keeps one reply small enough to send and to show.
const MAX_DIFF_BYTES: usize = 8 * 1024 * 1024;

type Result<T> = std::result::Result<T, String>;

fn storage(error: rusqlite::Error) -> String {
    format!("event log: {error}")
}

fn change(event: Event) -> Option<FileChange> {
    match event.body {
        EventBody::Change(change) => Some(change),
        _ => None,
    }
}

pub fn changes(store: &Store, query: ChangeQuery) -> Result<Vec<Event>> {
    select(store, query, None)
}

/// Only the changes in these worktrees.
pub fn changes_within(
    store: &Store,
    query: ChangeQuery,
    trees: &[WorktreeId],
) -> Result<Vec<Event>> {
    select(store, query, Some(trees))
}

fn select(store: &Store, query: ChangeQuery, only: Option<&[WorktreeId]>) -> Result<Vec<Event>> {
    let mut filter = ChangeFilter {
        worktrees: only.map(<[_]>::to_vec).unwrap_or_default(),
        after: query.after,
        newest: query.newest,
        limit: match query.limit {
            0 => MAX_CHANGES,
            limit => limit.min(MAX_CHANGES),
        },
        ..Default::default()
    };
    if let Some(id) = query.around {
        let unknown = "this thread is not known";
        let thread = store.thread(id).map_err(storage)?.ok_or(unknown)?;
        let start = store.thread_start(id).map_err(storage)?.ok_or(unknown)?;
        filter.worktrees = thread.worktrees;
        if let Some(only) = only {
            filter.worktrees.retain(|tree| only.contains(tree));
        }
        filter.after = query.after.max(start);
    }
    // For the store, no worktrees means all of them.
    if filter.worktrees.is_empty() && (only.is_some() || query.around.is_some()) {
        return Ok(Vec::new());
    }
    let mut events = store.changes(&filter).map_err(storage)?;
    if query.brief {
        for event in &mut events {
            if let EventBody::Change(change) = &mut event.body
                && let Body::Hunks(hunks) = &mut change.body
            {
                hunks.clear();
            }
        }
    }
    Ok(events)
}

pub fn diff(store: &Store, worktree: WorktreeId, base: Base) -> Result<Diff> {
    let tree = store
        .worktrees()
        .map_err(storage)?
        .into_iter()
        .find(|tree| tree.id == worktree)
        .ok_or("this worktree is not known")?;
    let tracked = store.tracked(worktree).map_err(storage)?;
    let at_head = |paths: &[String]| match (&tree.path, &tree.head) {
        (Some(path), Some(head)) => git::files_at(path, head, paths),
        _ => Ok(HashMap::new()),
    };
    let mut files: BTreeMap<String, (Option<Content>, Option<Content>)> = BTreeMap::new();
    let start = match base {
        Base::Head => {
            let mut head = at_head(&tracked.keys().cloned().collect::<Vec<_>>())?;
            for (path, now) in tracked {
                let before = head.remove(&path).flatten();
                files.insert(path, (before, now));
            }
            0
        }
        Base::Branch => {
            let (Some(path), Some(head)) = (&tree.path, &tree.head) else {
                return Err("this worktree has no commits here".into());
            };
            // A repository without a remote has no main line to compare with.
            let from = git::merge_base(path, head).unwrap_or_else(|| head.clone());
            let committed = git::changed(path, &from, head)?;
            let clean: Vec<String> = committed
                .into_iter()
                .filter(|path| !tracked.contains_key(path))
                .collect();
            let every: Vec<String> = tracked.keys().chain(&clean).cloned().collect();
            let mut before = git::files_at(path, &from, &every)?;
            let mut committed = git::files_at(path, head, &clean)?;
            for path in every {
                let now = match tracked.get(&path) {
                    Some(now) => now.clone(),
                    None => committed.remove(&path).flatten(),
                };
                let before = before.remove(&path).flatten();
                files.insert(path, (before, now));
            }
            0
        }
        Base::Thread(thread) => {
            let start = store
                .thread_start(thread)
                .map_err(storage)?
                .ok_or("this thread is not known")?;
            let first = store.first_changes(worktree, start).map_err(storage)?;
            let clean: Vec<String> = first
                .keys()
                .filter(|path| !tracked.contains_key(*path))
                .cloned()
                .collect();
            let mut head = at_head(&clean)?;
            for (path, before) in first {
                let before = match before {
                    Some(hash) => store.content(&hash).map_err(storage)?,
                    None => None,
                };
                let now = match tracked.get(&path) {
                    Some(now) => now.clone(),
                    None => head.remove(&path).flatten(),
                };
                files.insert(path, (before, now));
            }
            start
        }
    };
    let mut size = 0;
    let mut diff = Diff { files: Vec::new() };
    for (path, (before, now)) in files {
        if before == now {
            continue;
        }
        let (kind, mut body) = compare(before.as_ref(), now.as_ref());
        if let Body::Hunks(hunks) = &body {
            size += hunks
                .iter()
                .flat_map(|hunk| &hunk.lines)
                .map(String::len)
                .sum::<usize>();
            if size > MAX_DIFF_BYTES {
                body = Body::Opaque(Opaque::TooLarge);
            }
        }
        let origin = before.map(|content| content.hash);
        diff.files.push(FileDiff {
            authors: authors(store, worktree, &path, start, origin.as_deref())?,
            path,
            kind,
            body,
        });
    }
    Ok(diff)
}

/// Who wrote the changes that led from the content `origin` to the file as it is now.
fn authors(
    store: &Store,
    worktree: WorktreeId,
    path: &str,
    after: u64,
    origin: Option<&str>,
) -> Result<Vec<Author>> {
    let mut authors: Vec<Author> = Vec::new();
    let changes = history(store, worktree, path, after, None)?;
    for change in changes.iter().rev() {
        let known = authors
            .iter_mut()
            .find(|author| author.thread() == change.author.thread());
        match known {
            Some(author) if author.certainty() < change.author.certainty() => {
                *author = change.author;
            }
            Some(_) => {}
            None => authors.push(change.author),
        }
        if change.before.as_deref() == origin {
            break;
        }
    }
    authors.reverse();
    Ok(authors)
}

/// The latest changes to one file up to `until`, oldest first.
fn history(
    store: &Store,
    worktree: WorktreeId,
    path: &str,
    after: u64,
    until: Option<u64>,
) -> Result<Vec<FileChange>> {
    let mut events = store
        .changes(&ChangeFilter {
            worktrees: vec![worktree],
            path: Some(path.to_owned()),
            after,
            until,
            newest: true,
            limit: MAX_REPLAY,
            ..Default::default()
        })
        .map_err(storage)?;
    events.reverse();
    Ok(events.into_iter().filter_map(change).collect())
}

pub fn revision(store: &Store, seq: u64) -> Result<Revision> {
    let target = store
        .changes(&ChangeFilter {
            after: seq.saturating_sub(1),
            until: Some(seq),
            limit: 1,
            ..Default::default()
        })
        .map_err(storage)?
        .pop()
        .and_then(change)
        .ok_or("this change is not in the log")?;
    let text = |hash: &Option<String>| -> Result<Option<String>> {
        let Some(hash) = hash else { return Ok(None) };
        let content = store.content(hash).map_err(storage)?;
        Ok(content.and_then(|content| content.text().map(str::to_owned)))
    };

    let mut current = String::new();
    let mut hash = None;
    let mut labels: Vec<Option<Author>> = Vec::new();
    for change in history(store, target.worktree, &target.path, 0, Some(seq))? {
        if change.before != hash {
            // Something that was not recorded as an edit, such as a checkout, came between.
            let before = text(&change.before)?.unwrap_or_default();
            labels = carry_labels(&current, &before, &labels, None);
            current = before;
        }
        let after = text(&change.after)?.unwrap_or_default();
        labels = carry_labels(&current, &after, &labels, Some(change.author));
        current = after;
        hash = change.after;
    }

    let mut authors = Vec::new();
    let lines = labels
        .into_iter()
        .map(|label| {
            let author = label?;
            let index = authors
                .iter()
                .position(|known| *known == author)
                .unwrap_or_else(|| {
                    authors.push(author);
                    authors.len() - 1
                });
            Some(index as u32)
        })
        .collect();
    Ok(Revision {
        before: text(&target.before)?,
        after: text(&target.after)?,
        authors,
        lines,
    })
}

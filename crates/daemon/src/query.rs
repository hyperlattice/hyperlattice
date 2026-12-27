//! Answers questions about the recorded history.

use crate::diff::{Content, carry_labels, compare};
use crate::git;
use crate::protocol::{Base, ChangeQuery, Diff, FileDiff, Revision};
use crate::store::{ChangeFilter, ChangeInfo, Store};
use hl_core::{Author, Body, Event, EventBody, Hunk, Opaque, WorktreeId};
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
        .worktree(worktree)
        .map_err(storage)?
        .ok_or("this worktree is not known")?;
    let at_head = |paths: &[String]| match (&tree.path, &tree.head) {
        (Some(path), Some(head)) => git::files_at(path, head, paths),
        _ => Ok(HashMap::new()),
    };
    let mut files: BTreeMap<String, (Option<Content>, Option<Content>)> = BTreeMap::new();
    let start = match base {
        Base::Head => {
            let tracked = store.tracked(worktree).map_err(storage)?;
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
            let tracked = store.tracked(worktree).map_err(storage)?;
            let committed = if from == *head {
                Vec::new()
            } else {
                git::changed(path, &from, head)?
            };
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
            let tracked = store
                .tracked_where(worktree, |path| first.contains_key(path))
                .map_err(storage)?;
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
    let changes = store
        .change_info(&ChangeFilter {
            worktrees: vec![worktree],
            path: Some(path.to_owned()),
            after,
            newest: true,
            limit: MAX_REPLAY,
            ..Default::default()
        })
        .map_err(storage)?;
    for change in changes {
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

/// Apply the line moves already recorded by the watcher. Unchanged spans keep their
/// labels. If the saved base doesn't match, fall back to comparing the two texts.
fn apply_hunks<T: Copy>(labels: &[T], hunks: &[Hunk], label: T) -> Option<Vec<T>> {
    let mut next = Vec::with_capacity(labels.len());
    let mut old = 0;
    for run in hl_loop::runs(hunks) {
        let start = run.replaced.0.checked_sub(1)? as usize;
        next.extend_from_slice(labels.get(old..start)?);
        if next.len() + 1 != run.now.start as usize {
            return None;
        }
        next.extend(std::iter::repeat_n(label, run.now.len()));
        old = run.replaced.1 as usize;
    }
    next.extend_from_slice(labels.get(old..)?);
    Some(next)
}

fn revision_text(store: &Store, hash: &Option<String>) -> rusqlite::Result<Option<String>> {
    let Some(hash) = hash else { return Ok(None) };
    let content = store.content(hash)?;
    Ok(content.and_then(|content| content.text().map(str::to_owned)))
}

pub(crate) fn replay_labels(store: &Store, seq: u64) -> Result<(ChangeInfo, Vec<Option<Author>>)> {
    let target = store
        .change_at(seq)
        .map_err(storage)?
        .ok_or("this change is not in the log")?;

    let mut hash = None;
    let mut labels: Vec<Option<Author>> = Vec::new();
    store
        .replay(&target, MAX_REPLAY, |change| {
            if change.before != hash {
                // Something that was not recorded as an edit, such as a checkout, came between.
                let current = revision_text(store, &hash)?.unwrap_or_default();
                let before = revision_text(store, &change.before)?.unwrap_or_default();
                labels = carry_labels(&current, &before, &labels, None);
            }
            let label = Some(change.author);
            labels = if let Body::Hunks(hunks) = &change.body
                && let Some(next) = apply_hunks(&labels, hunks, label)
            {
                next
            } else {
                let before = revision_text(store, &change.before)?.unwrap_or_default();
                let after = revision_text(store, &change.after)?.unwrap_or_default();
                carry_labels(&before, &after, &labels, label)
            };
            hash = change.after;
            Ok(())
        })
        .map_err(storage)?;

    Ok((target, labels))
}

pub fn revision(store: &Store, seq: u64) -> Result<Revision> {
    let (target, labels) = replay_labels(store, seq)?;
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
        before: revision_text(store, &target.before).map_err(storage)?,
        after: revision_text(store, &target.after).map_err(storage)?,
        authors,
        lines,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::hunks;

    #[test]
    fn replaying_hunks_keeps_the_same_labels_as_comparing_texts() {
        let texts = [
            "",
            "one",
            "one\n",
            "two\none\n",
            "two\n\ntwo\n",
            "one\ntwo\nthree\n4\n5\n6\n7\n8\n9\n10\n",
            "added\ntwo\nthree\n4\n5\n6\n7\n8\n9\nten",
            "one\rtwo\rthree",
        ];
        for before in texts {
            let count = carry_labels("", before, &[], 0).len();
            let labels: Vec<_> = (0..count).collect();
            for after in texts {
                let next = apply_hunks(&labels, &hunks(before, after), count);
                assert_eq!(
                    next,
                    Some(carry_labels(before, after, &labels, count)),
                    "{before:?} to {after:?}"
                );
            }
        }
    }
}

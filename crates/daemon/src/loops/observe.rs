use super::*;
use crate::{core, query, store::ChangeFilter};
use hl_core::{ActivityKind, Body, Footprint, Presence, Worktree};
use std::collections::HashMap;

type Actions = Vec<(LoopId, RequestId, LoopAction)>;

fn observed_loops(d: &Snapshot, me: MachineId) -> impl Iterator<Item = &LoopState> {
    d.state
        .loops
        .values()
        .filter(move |s| d.joined(s, me) && s.role(me) >= Some(Role::Participant))
}

pub(super) fn start(shared: &Arc<Shared>) {
    let weak = Arc::downgrade(shared);
    tokio::spawn(async move {
        let mut last = None;
        let mut refresh = tokio::time::Instant::now();
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            let Some(shared) = weak.upgrade() else { return };
            if shared.settings().paused {
                continue;
            }
            if shared.loops.get().state.loops.is_empty() {
                last = None;
                continue;
            }
            let seq = *shared.latest.borrow();
            if tokio::time::Instant::now() >= refresh {
                let _guard = shared.loops.writer.lock().await;
                if reload(&shared).is_err() {
                    continue;
                }
                for id in shared.loops.get().state.loops.keys() {
                    shared.push(Message::LoopChanged(*id))
                }
                refresh = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
                last = None;
            }
            if observed_loops(&shared.loops.get(), shared.machine)
                .next()
                .is_none()
            {
                last = None;
                continue;
            }
            let (tx, rx) = tokio::sync::oneshot::channel();
            if shared.core.send(core::Message::Notes(tx)).is_err() {
                return;
            }
            let Ok(notes) = rx.await else { return };
            let files = last != Some(seq);
            let copy = shared.clone();
            let Ok(Ok(actions)) =
                tokio::task::spawn_blocking(move || collect(&copy, notes, files)).await
            else {
                continue;
            };
            if actions.is_empty() || apply(&shared, actions).await.is_ok() {
                last = Some(seq)
            }
        }
    });
}
fn collect(
    shared: &Shared,
    notes: HashMap<SessionId, core::Notes>,
    files: bool,
) -> Result<Actions, String> {
    let me = shared.machine;
    let store = shared.reader()?;
    let deny = shared.settings().deny_list()?;
    let now = Utc::now();
    let trees = store.worktrees().map_err(err)?;
    let threads = store.threads().map_err(err)?;
    let states = observed_loops(&shared.loops.get(), me)
        .cloned()
        .collect::<Vec<_>>();
    let mut actions = vec![];
    for s in &states {
        let lid = s.info.id;
        let mut changed = HashMap::<SessionId, BTreeSet<String>>::new();
        if files {
            for tree in trees
                .iter()
                .filter(|t| t.repo.id == s.info.repo && t.path.is_some())
            {
                footprints(&store, s, tree, &mut changed, &mut actions)?;
            }
        }
        let mut digested = BTreeSet::new();
        for tree in trees.iter().filter(|t| t.repo.id == s.info.repo) {
            let Some(root) = &tree.path else { continue };

            for t in threads.iter().filter(|t| {
                t.worktrees.contains(&tree.id) && t.updated_at > now - chrono::Duration::days(7)
            }) {
                let key = (me, t.id);
                let old = s.digests.get(&key);
                let note = notes.get(&t.id);
                let mut digest = Digest {
                    thread: t.id,
                    title: crate::share::prose(&t.title).chars().take(240).collect(),
                    goal: note
                        .and_then(|n| n.goal.as_deref())
                        .map(crate::share::prose)
                        .or_else(|| old.map(|d| d.goal.clone()))
                        .unwrap_or_default(),
                    plan: note
                        .map(|n| n.plan.iter().map(|p| crate::share::prose(p)).collect())
                        .unwrap_or_default(),
                    files: changed
                        .get(&t.id)
                        .map(|c| c.iter().take(100).cloned().collect())
                        .or_else(|| old.map(|d| d.files.clone()))
                        .unwrap_or_default(),
                    summary: old.and_then(|d| d.summary.clone()),
                    updated_at: old
                        .map_or(t.updated_at, |d| d.updated_at.max(t.updated_at))
                        .min(now),
                };
                digest.files.retain(|p| !deny.denies(p));
                if digested.insert(t.id) && !digest.title.is_empty() && old != Some(&digest) {
                    actions.push((lid, request(), LoopAction::Digest(digest.clone())))
                }
                if let Some(n) = note {
                    for (path, at) in &n.reads {
                        let Ok(path) = path.strip_prefix(root) else {
                            continue;
                        };
                        let path = path.to_string_lossy().replace('\\', "/");
                        if !deny.denies(&path)
                            && hl_loop::is_safe_path(&path)
                            && *at > now - chrono::Duration::minutes(15)
                        {
                            presence(
                                s,
                                tree,
                                t.id,
                                path,
                                ActivityKind::Reading,
                                *at,
                                &mut actions,
                            )
                        }
                    }
                }
                for word in digest.plan.iter().flat_map(|p| p.split_whitespace()) {
                    let path = word.trim_matches(['`', '"', ',', '(', ')']);
                    if path.contains('/')
                        && hl_loop::is_safe_path(path)
                        && !deny.denies(path)
                        && root.join(path).is_file()
                    {
                        presence(
                            s,
                            tree,
                            t.id,
                            path.to_owned(),
                            ActivityKind::Next,
                            t.updated_at,
                            &mut actions,
                        )
                    }
                }
            }
        }
    }
    actions.retain(|(_, _, a)| hl_loop::check(a).is_ok());
    Ok(actions)
}
fn presence(
    s: &LoopState,
    tree: &Worktree,
    thread: SessionId,
    path: String,
    kind: ActivityKind,
    at: chrono::DateTime<Utc>,
    actions: &mut Actions,
) {
    if at > Utc::now() - chrono::Duration::minutes(30)
        && s.presence
            .get(&(tree.machine, thread, path.clone()))
            .is_none_or(|p| p.at < at)
    {
        actions.push((
            s.info.id,
            request(),
            LoopAction::Presence(Presence {
                thread,
                path,
                kind,
                at,
            }),
        ))
    }
}

fn footprints(
    store: &Store,
    s: &LoopState,
    tree: &Worktree,
    changed: &mut HashMap<SessionId, BTreeSet<String>>,
    actions: &mut Actions,
) -> Result<(), String> {
    let mut recent = HashMap::new();
    let mut latest = HashMap::new();
    let since = Utc::now() - chrono::Duration::days(3);
    for c in store
        .change_info(&ChangeFilter {
            worktrees: vec![tree.id],
            newest: true,
            limit: 1500,
            ..Default::default()
        })
        .map_err(err)?
    {
        if c.at < since {
            break;
        }
        latest.entry(c.path.clone()).or_insert((c.seq, c.after));
        let Some(id) = c.author.thread() else {
            continue;
        };
        if !hl_loop::is_safe_path(&c.path) {
            continue;
        }
        changed.entry(id).or_default().insert(c.path.clone());
        if let std::collections::hash_map::Entry::Vacant(slot) = recent.entry((id, c.path.clone()))
        {
            slot.insert(c.at);
            presence(s, tree, id, c.path, ActivityKind::Writing, c.at, actions);
        }
    }
    let mut seen = BTreeSet::new();
    if !recent.is_empty() {
        let Some(root) = &tree.path else {
            return Ok(());
        };
        let anchor = tree
            .head
            .as_ref()
            .and_then(|head| crate::git::merge_base(root, head))
            .or_else(|| tree.head.clone());
        let paths = recent
            .keys()
            .map(|(_, path)| path.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let tracked = store
            .tracked_where(tree.id, |path| {
                paths.binary_search_by(|p| p.as_str().cmp(path)).is_ok()
            })
            .map_err(err)?;
        let before = match &anchor {
            Some(base) => crate::git::files_at(root, base, &paths)?,
            None => HashMap::new(),
        };
        let clean = paths
            .iter()
            .filter(|p| !tracked.contains_key(*p))
            .cloned()
            .collect::<Vec<_>>();
        let head = match &tree.head {
            Some(head) if Some(head) != anchor.as_ref() => {
                crate::git::files_at(root, head, &clean)?
            }
            _ => HashMap::new(),
        };
        for path in paths {
            let Some((seq, hash)) = latest.get(&path) else {
                continue;
            };
            let Some(now) = tracked.get(&path).or_else(|| head.get(&path)) else {
                continue;
            };
            let old = before.get(&path).and_then(Option::as_ref);
            if old == now.as_ref() || hash.as_ref() != now.as_ref().map(|c| &c.hash) {
                continue;
            }
            let labels = query::revision(store, *seq).ok();
            let (_, body) = crate::diff::compare(old, now.as_ref());
            for (&thread, _) in changed.iter().filter(|(_, files)| files.contains(&path)) {
                let Some(&at) = recent.get(&(thread, path.clone())) else {
                    continue;
                };
                let mut base = anchor.clone();
                let lines = match &body {
                    Body::Hunks(h) => hl_loop::runs(h)
                        .into_iter()
                        .filter(|run| {
                            run.now.is_empty()
                                || labels.as_ref().is_none_or(|r| {
                                    run.now.clone().any(|i| {
                                        r.lines
                                            .get(i as usize - 1)
                                            .copied()
                                            .flatten()
                                            .and_then(|index| r.authors.get(index as usize))
                                            .and_then(|a| a.thread())
                                            == Some(thread)
                                    })
                                })
                        })
                        .map(|r| r.replaced)
                        .take(1000)
                        .collect(),
                    Body::Opaque(_) => {
                        base = None;
                        vec![(1, 0)]
                    }
                };
                let key = (tree.machine, thread, tree.id, path.clone());
                let fp = Footprint {
                    thread,
                    worktree: tree.id,
                    path: path.clone(),
                    merge_base: base,
                    lines,
                    at,
                };
                if !fp.lines.is_empty() {
                    if s.footprints.get(&key) != Some(&fp) {
                        actions.push((s.info.id, request(), LoopAction::Footprint(fp)))
                    }
                    seen.insert(key);
                }
            }
        }
    }
    for (key, fp) in &s.footprints {
        if key.0 == tree.machine && key.2 == tree.id && !seen.contains(key) {
            let mut removed = fp.clone();
            removed.lines.clear();
            removed.merge_base = None;
            actions.push((s.info.id, request(), LoopAction::Footprint(removed)))
        }
    }
    Ok(())
}

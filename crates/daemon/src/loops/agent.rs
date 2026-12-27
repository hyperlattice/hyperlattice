use super::*;
use crate::core::resolve;
use crate::protocol::{AgentCall, AgentReply, Caller};
use hl_core::{Claim, ClaimId, Footprint, Mention, Post, Thread, Worktree};
use hl_loop::Page;

const STOPPED: &str = "Hyperlattice stopped this write once, because another thread is working on \
                       the same code. Read what loop_context says about this file. Then change your \
                       approach, or repeat the write to go ahead.\n";

fn identify(shared: &Shared, caller: &Caller) -> Result<(Worktree, Thread), String> {
    let store = shared.reader()?;
    let cwd = resolve(&caller.cwd);
    let tree = store
        .worktrees()
        .map_err(err)?
        .into_iter()
        .filter(|t| t.path.as_ref().is_some_and(|root| cwd.starts_with(root)))
        .max_by_key(|t| t.path.as_ref().map(|p| p.components().count()))
        .ok_or("No watched repository here")?;
    let candidates = match &caller.native_id {
        Some(id) => store.thread_candidates(id),
        None => store.threads(),
    };
    let thread = candidates
        .map_err(err)?
        .into_iter()
        .filter(|t| {
            t.worktrees.contains(&tree.id)
                && caller
                    .native_id
                    .as_ref()
                    .is_none_or(|id| *id == t.native_id || *id == t.id.to_string())
        })
        .max_by_key(|t| t.updated_at)
        .ok_or("This thread has not been discovered yet")?;
    Ok((tree, thread))
}

pub(super) async fn answer(
    shared: &Shared,
    caller: Caller,
    call: AgentCall,
) -> Result<AgentReply, String> {
    if shared.settings().paused {
        return Ok(AgentReply::default());
    }
    let (tree, thread) = identify(shared, &caller)?;
    let me = shared.machine;
    let now = Utc::now();
    let loops = {
        let d = shared.loops.get();
        d.state
            .loops
            .values()
            .filter(|s| d.joined(s, me) && s.info.repo == tree.repo.id)
            .cloned()
            .collect::<Vec<_>>()
    };
    let mut page = Page::default();
    let mut warn = false;
    let id = thread.id;
    let mut deliveries = Vec::new();
    let relative = |p: &std::path::Path| {
        let path = resolve(&caller.cwd.join(p));
        path.strip_prefix(tree.path.as_ref()?)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .filter(|p| hl_loop::is_safe_path(p))
    };
    let checks_write = matches!(call, AgentCall::CheckWrite { .. });
    if matches!(
        call,
        AgentCall::Context { .. } | AgentCall::CheckWrite { .. }
    ) {
        for s in &loops {
            match &call {
                AgentCall::CheckWrite { paths, .. } => {
                    for path in paths.iter().filter_map(|p| relative(p)) {
                        let intent = Footprint {
                            thread: id,
                            worktree: tree.id,
                            path,
                            merge_base: None,
                            lines: vec![],
                            at: now,
                        };
                        let warnings = shared
                            .loops
                            .first_time(id, hl_loop::before_write(s, &intent, now));
                        warn |= hl_loop::warned(&mut page, &warnings, id);
                    }
                }
                AgentCall::Context { path } => {
                    warn |= hl_loop::warned(&mut page, &hl_loop::warnings(s, now), id);
                    for claim in s.claims(now).filter(|c| c.thread == id) {
                        warn |= hl_loop::claimed(&mut page, s, claim, now);
                    }
                    let normalized = path.as_deref().and_then(|p| relative(p.as_ref()));
                    hl_loop::context(&mut page, s, normalized.as_deref().or(path.as_deref()), now);
                }
                _ => {}
            }
        }
        if warn
            || !matches!(
                call,
                AgentCall::CheckWrite {
                    can_pass_text: false,
                    ..
                }
            )
        {
            let mut d = shared.loops.get();
            for s in &loops {
                for p in &s.posts {
                    let key = post_key(s, p);
                    let delivered = format!("{key}:{id}");
                    let allowed = d
                        .local
                        .decisions
                        .get(&key)
                        .copied()
                        .unwrap_or(p.machine == me || d.local.trusted.contains(&s.info.id));
                    if allowed
                        && p.thread != Some(id)
                        && (p.to.is_empty()
                            || p.to.contains(&Mention::Person(me))
                            || p.to.contains(&Mention::Thread(id)))
                        && !d.local.delivered.contains(&delivered)
                        && hl_loop::delivery(&mut page, p)
                    {
                        deliveries.push(delivered);
                    }
                }
            }
            if !deliveries.is_empty() {
                d.save(shared, |l| l.delivered.extend(deliveries))?
            }
        }
    } else {
        let [s] = loops.as_slice() else {
            return Err("Choose a repository with one joined loop".into());
        };
        let lid = s.info.id;
        let role = s.role(me).ok_or("Join the loop first")?;
        let own = s.claims(now).any(|c| c.thread == id);
        if hl_hub::roster::thread_role(role, true, own) < Role::Participant {
            return Err("A viewer cannot post, claim or search".into());
        }
        let (req, action) = match call {
            AgentCall::Claim {
                request,
                globs,
                note,
            } => {
                let claim = Claim {
                    id: ClaimId(uuid::Uuid::new_v5(&lid.0, request.0.as_bytes())),
                    thread: id,
                    machine: me,
                    globs,
                    note,
                    expires_at: now + chrono::Duration::hours(2),
                };
                hl_loop::check(&LoopAction::Claim(claim.clone())).map_err(err)?;
                warn = hl_loop::claimed(&mut page, s, &claim, now);
                (request, LoopAction::Claim(claim))
            }
            AgentCall::Post { request, text, to } => {
                let to = to
                    .iter()
                    .map(|name| hl_loop::find(s, name).ok_or("Unknown or ambiguous recipient"))
                    .collect::<Result<Vec<_>, _>>()?;
                let post = Post {
                    id: PostId(uuid::Uuid::new_v5(&lid.0, request.0.as_bytes())),
                    machine: me,
                    thread: Some(id),
                    text,
                    to,
                    at: now,
                };
                page.push(serde_json::json!({"post_id":post.id}));
                (request, LoopAction::Post(post))
            }
            AgentCall::Summarize { request, summary } => {
                let mut digest = s.digests.get(&(me, id)).cloned().unwrap_or(Digest {
                    thread: id,
                    title: thread.title,
                    goal: String::new(),
                    plan: vec![],
                    files: vec![],
                    summary: None,
                    updated_at: now,
                });
                digest.summary = Some(crate::share::prose(&summary));
                digest.updated_at = now;
                (request, LoopAction::Digest(digest))
            }
            AgentCall::Search { query } => {
                let text = search::run(shared, lid, Some(id), &query).await?;
                return Ok(AgentReply { text, warn: false });
            }
            _ => return Err("Unsupported agent request".into()),
        };
        apply(shared, vec![(lid, req, action)]).await?;
    }
    let mut text = page.finish();
    if checks_write && warn {
        text.insert_str(0, STOPPED);
    }
    Ok(AgentReply { text, warn })
}

//! Local policy is kept apart from the replicated operations.
mod agent;
mod observe;
mod search;

use crate::protocol::{Call, LoopView, Message, Pending};
use crate::server::{Home, Shared, json, write_private};
use crate::store::Store;
use chrono::Utc;
use hl_core::{
    Digest, EventBody, LoopAction, LoopId, LoopOp, MachineId, Member, PostId, RepoId, RequestId,
    Role, SessionId, Severity, Warning,
};
use hl_loop::{LoopState, State};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
struct Local {
    joined: BTreeSet<LoopId>,
    trusted: BTreeSet<LoopId>,
    decisions: BTreeMap<String, bool>,
    delivered: BTreeSet<String>,
    searches: BTreeMap<LoopId, search::Cache>,
}

struct Snapshot {
    state: State,
    local: Local,
    requests: BTreeSet<(MachineId, RequestId)>,
}

pub struct Loops {
    data: Mutex<Snapshot>,
    writer: tokio::sync::Mutex<()>,
    search: tokio::sync::Mutex<()>,
    /// Warnings that already stopped a write. A claim warns; it must not lock.
    stopped: Mutex<BTreeSet<(SessionId, String)>>,
}
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn request() -> RequestId {
    RequestId::new(uuid::Uuid::new_v4().to_string())
}
fn read_ops(store: &Store) -> Result<Vec<LoopOp>, String> {
    store.loop_ops().map_err(err)
}

impl Loops {
    pub fn load(home: &Home) -> Result<Self, String> {
        let local = match std::fs::read(home.folder().join("loops.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(err)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Local::default(),
            Err(e) => return Err(err(e)),
        };
        Ok(Self {
            data: Mutex::new(Snapshot {
                state: State::default(),
                local,
                requests: BTreeSet::new(),
            }),
            writer: Default::default(),
            search: Default::default(),
            stopped: Default::default(),
        })
    }
    /// The warnings that have not stopped this thread before.
    fn first_time(&self, thread: SessionId, mut warnings: Vec<Warning>) -> Vec<Warning> {
        let mut stopped = self.stopped.lock().unwrap_or_else(|e| e.into_inner());
        warnings.retain(|w| w.severity != Severity::Low && stopped.insert((thread, w.id.clone())));
        warnings
    }
    fn get(&self) -> MutexGuard<'_, Snapshot> {
        self.data.lock().unwrap_or_else(|e| e.into_inner())
    }
}
impl Snapshot {
    fn joined(&self, s: &LoopState, me: MachineId) -> bool {
        s.role(me).is_some() && (s.creator == me || self.local.joined.contains(&s.info.id))
    }
    fn save(&mut self, shared: &Shared, change: impl FnOnce(&mut Local)) -> Result<(), String> {
        let mut local = self.local.clone();
        change(&mut local);
        write_private(
            &shared.home.folder().join("loops.json"),
            &serde_json::to_vec(&local).map_err(err)?,
        )
        .map_err(err)?;
        self.local = local;
        Ok(())
    }
    fn pending(&self, me: MachineId) -> Vec<Pending> {
        self.state
            .loops
            .values()
            .filter(|s| self.joined(s, me) && !self.local.trusted.contains(&s.info.id))
            .flat_map(|s| {
                s.posts
                    .iter()
                    .filter(|p| {
                        // Only the sender says whether a person or an agent wrote a post, so
                        // that cannot decide whether it needs approval.
                        p.machine != me && !self.local.decisions.contains_key(&post_key(s, p))
                    })
                    .map(|p| Pending {
                        loop_id: s.info.id,
                        post: p.clone(),
                    })
            })
            .collect()
    }
}
fn post_key(s: &LoopState, p: &hl_core::Post) -> String {
    format!("{}:{}:{}", s.info.id, p.machine, p.id)
}
fn committed_requests(me: MachineId, ops: Vec<LoopOp>) -> BTreeSet<(MachineId, RequestId)> {
    // Local retries cover every action. Peers' slots are keyed separately in the store.
    ops.into_iter()
        .filter(|o| o.machine == me || hl_loop::slot(o).is_none())
        .map(|o| (o.machine, o.request))
        .collect()
}
fn reload(shared: &Shared) -> Result<(), String> {
    let ops = read_ops(&shared.reader()?)?;
    let state = State::fold(&ops, Utc::now());
    let requests = committed_requests(shared.machine, ops);
    let mut data = shared.loops.get();
    data.state = state;
    data.requests = requests;
    Ok(())
}
pub fn start(shared: &Arc<Shared>) {
    if let Err(e) = reload(shared) {
        eprintln!("Cannot load loops: {e}")
    }
    observe::start(shared);
    search::monitor(shared);
}
pub async fn receive(shared: &Arc<Shared>, from: MachineId, ops: Vec<LoopOp>) {
    if from == shared.machine || shared.settings().paused {
        return;
    }
    let _guard = shared.loops.writer.lock().await;
    let cap = crate::hub::role(shared, from);
    let now = Utc::now();
    let mut known = shared
        .loops
        .get()
        .state
        .loops
        .keys()
        .copied()
        .collect::<BTreeSet<_>>();
    let ops = ops
        .into_iter()
        .filter(|o| {
            if o.machine != from
                || o.request.0.len() > 256
                || hl_loop::check(&o.action).is_err()
                || o.at > now + hl_loop::MAX_SKEW
            {
                return false;
            }
            if cap.is_some_and(|r| r < hl_loop::needs(&o.action)) {
                return false;
            }
            if matches!(o.action, LoopAction::Create { .. }) && !known.insert(o.loop_id) {
                return false;
            }
            let key = (from, o.request.clone());
            let committed = shared.loops.get().requests.contains(&key);
            !committed || hl_loop::slot(o).is_some()
        })
        .collect::<Vec<_>>();
    if ops.is_empty() {
        return;
    }
    if let Ok(new) = shared.import(ops).await
        && !new.is_empty()
        && reload(shared).is_ok()
    {
        for id in new.iter().map(|o| o.loop_id).collect::<BTreeSet<_>>() {
            shared.push(Message::LoopChanged(id))
        }
    }
}
pub fn own_ops(store: &Store, shared: &Shared, peer: MachineId) -> Result<Vec<LoopOp>, String> {
    Ok(read_ops(store)?
        .into_iter()
        .filter(|o| {
            o.machine == shared.machine
                && may_see(shared, peer, o)
                && hl_loop::is_current(o, Utc::now())
        })
        .collect())
}
pub fn shares_repo(shared: &Shared, peer: MachineId, repo: RepoId) -> bool {
    let d = shared.loops.get();
    d.state
        .loops
        .values()
        .any(|s| s.info.repo == repo && d.joined(s, shared.machine) && s.role(peer).is_some())
}
pub fn is_member(shared: &Shared, peer: MachineId, id: LoopId) -> bool {
    let d = shared.loops.get();
    d.state
        .loops
        .get(&id)
        .is_some_and(|s| d.joined(s, shared.machine) && s.role(peer).is_some())
}
pub fn may_see(shared: &Shared, peer: MachineId, op: &LoopOp) -> bool {
    is_member(shared, peer, op.loop_id)
        || matches!(&op.action,LoopAction::RemoveMember{machine, ..} if *machine==peer)
}
pub(crate) fn digest(shared: &Shared, thread: SessionId) -> Option<Digest> {
    let d = shared.loops.get();
    d.state
        .loops
        .values()
        .filter(|s| d.joined(s, shared.machine))
        .filter_map(|s| s.digest(thread))
        .max_by_key(|x| x.updated_at)
        .cloned()
}

async fn apply(
    shared: &Shared,
    actions: Vec<(LoopId, RequestId, LoopAction)>,
) -> Result<(), String> {
    let _guard = shared.loops.writer.lock().await;
    let mut state = shared.loops.get().state.clone();
    let mut bodies = Vec::new();
    let me = shared.machine;
    let cap = crate::hub::role(shared, me);
    for (id, request, mut action) in actions {
        if cap.is_some_and(|role| role < hl_loop::needs(&action)) {
            return Err("Your organization role does not allow this action".into());
        }
        if request.0.len() > 256 {
            return Err("Request ID is too long".into());
        }
        if shared.loops.get().requests.contains(&(me, request.clone())) {
            continue;
        }
        if let Some(s) = state.loops.get(&id) {
            if !shared.loops.get().joined(s, me) {
                return Err("Join this loop first".into());
            }
            if let LoopAction::Post(p) = &mut action
                && p.to.is_empty()
            {
                p.to = hl_loop::mentions(s, &p.text)
            }
            match &mut action {
                LoopAction::RemoveMember { machine, seen } => {
                    *seen = Some(s.changes_by(*machine));
                }
                LoopAction::SetMember { member, seen } => {
                    // Only a lower role ends what someone may do.
                    let lower = s
                        .role(member.machine)
                        .is_some_and(|role| member.role < role);
                    *seen = lower.then(|| s.changes_by(member.machine));
                }
                _ => {}
            }
        }
        let at = state.next_time(id, Utc::now());
        let op = LoopOp {
            loop_id: id,
            machine: me,
            at,
            request,
            action,
        };
        state.apply(&op).map_err(err)?;
        bodies.push(EventBody::Loop { op });
    }
    if !bodies.is_empty() {
        let events = shared.record(bodies).await?;
        let mut d = shared.loops.get();
        d.state = state;
        for event in events {
            if let EventBody::Loop { op } = event.body {
                d.requests.insert((me, op.request));
                shared.push(Message::LoopChanged(op.loop_id));
            }
        }
    }
    Ok(())
}
fn decide(shared: &Shared, post: PostId, approve: bool) -> Result<Value, String> {
    let mut d = shared.loops.get();
    let mut pending = d
        .pending(shared.machine)
        .into_iter()
        .filter(|p| p.post.id == post);
    let Some(p) = pending.next() else {
        return Ok(json(&false));
    };
    if pending.next().is_some() {
        return Err("Ambiguous message ID".into());
    }
    let key = post_key(&d.state.loops[&p.loop_id], &p.post);
    d.save(shared, |l| {
        l.decisions.insert(key, approve);
    })?;
    shared.push(Message::LoopChanged(p.loop_id));
    Ok(json(&true))
}
pub async fn answer(shared: &Arc<Shared>, call: Call) -> Result<Value, String> {
    let me = shared.machine;
    match call {
        Call::Loops => {
            let cap = crate::hub::role(shared, me);
            let d = shared.loops.get();
            let now = Utc::now();
            let views = d
                .state
                .loops
                .values()
                .filter(|s| s.role(me).is_some())
                .map(|s| LoopView {
                    info: s.info.clone(),
                    role: s
                        .role(me)
                        .map(|role| cap.map_or(role, |limit| limit.min(role))),
                    joined: d.joined(s, me),
                    trusted: d.local.trusted.contains(&s.info.id),
                    claims: s.claims(now).cloned().collect(),
                    digests: s.digests.values().cloned().collect(),
                    posts: s.posts.clone(),
                    presence: s.presence.values().cloned().collect(),
                    warnings: hl_loop::warnings(s, now),
                })
                .collect::<Vec<_>>();
            return Ok(json(&views));
        }
        Call::Act {
            request: req,
            loop_id: id,
            action,
        } => {
            let create = matches!(action, LoopAction::Create { .. });
            let mut actions = vec![(id, req.clone(), action)];
            if create {
                let m = shared.machine();
                actions.push((
                    id,
                    RequestId::new(format!("creator:{req}")),
                    LoopAction::SetMember {
                        member: Member {
                            machine: me,
                            name: m.owner.unwrap_or(m.name),
                            role: Role::Admin,
                        },
                        seen: None,
                    },
                ));
            }
            apply(shared, actions).await?;
        }
        Call::Inbox => return Ok(json(&shared.loops.get().pending(me))),
        Call::Decide { post, approve } => return decide(shared, post, approve),
        Call::JoinLoop { loop_id } | Call::Trust { loop_id, .. } => {
            let mut d = shared.loops.get();
            let s = d
                .state
                .loops
                .get(&loop_id)
                .filter(|s| s.role(me).is_some())
                .ok_or("Unknown loop")?;
            if let Call::Trust { trusted, .. } = call {
                if !d.joined(s, me) {
                    return Err("Join this loop first".into());
                }
                d.save(shared, |l| {
                    if trusted {
                        l.trusted.insert(loop_id);
                    } else {
                        l.trusted.remove(&loop_id);
                    }
                })?;
            } else {
                d.save(shared, |l| {
                    l.joined.insert(loop_id);
                })?
            }
            shared.push(Message::LoopChanged(loop_id));
        }
        Call::SetSearchKey { key } => search::set_key(shared, &key)?,
        Call::Agent { caller, call } => {
            return agent::answer(shared, caller, call).await.map(|r| json(&r));
        }
        _ => return Err("Unknown loop request".into()),
    }
    Ok(Value::Null)
}

#[test]
fn peer_slots_do_not_reserve_ordinary_request_ids() {
    let me = MachineId::from_u128(1);
    let peer = MachineId::from_u128(2);
    let at = Utc::now();
    let slot = LoopOp {
        machine: peer,
        loop_id: LoopId::from_u128(3),
        request: request(),
        at,
        action: LoopAction::Presence(hl_core::Presence {
            thread: SessionId::from_u128(4),
            path: "src/lib.rs".into(),
            kind: hl_core::ActivityKind::Reading,
            at,
        }),
    };
    let local = LoopOp {
        machine: me,
        ..slot.clone()
    };
    let requests = committed_requests(me, vec![local, slot.clone()]);
    assert_eq!(requests, BTreeSet::from([(me, slot.request.clone())]));

    let key = (peer, slot.request.clone());
    let ordinary = LoopOp {
        action: LoopAction::Edit {
            name: Some("Renamed".into()),
            brief: None,
        },
        ..slot
    };
    assert!(committed_requests(me, vec![ordinary]).contains(&key));
}

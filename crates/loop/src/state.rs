//! What a set of operations adds up to.
//!
//! Operations are applied in the order `(at, request, machine)`, so the order in which they
//! arrive never matters. Six rules keep that true with real clocks and unreliable peers:
//!
//! - **Slots.** A thread's digest, its footprint of a file, and its presence in a file each
//!   have a slot, and only the last operation in a slot counts, even if a role then forbids
//!   it. A machine that stored only the last one therefore agrees with one that saw them all.
//! - **Clock skew.** An operation dated more than `MAX_SKEW` after now is held back until its
//!   time comes. Clocks that are roughly right then agree on what counts, and a clock that is
//!   a year ahead decides nothing for a year instead of winning for good. Operations are not
//!   moved to an earlier time, because no two machines would pick the same one.
//! - **Expiry.** Operations in slots stop counting after a while, so they can be deleted.
//! - **Seniority.** An admin cannot remove or lower someone who has been an admin for longer.
//!   Two admins who remove each other would otherwise both win, depending on the dates that
//!   they choose. The creator comes first.
//! - **Removal is final.** Whoever removes or lowers a member names the changes to the loop
//!   that it has seen from that member. The others are left out of the fold, whatever their
//!   date, so nobody can undo a removal, or let someone else in, by dating a change before it.
//!   This holds even if one of those others already made the member leave.
//! - **Late operations** may change what later ones were allowed to do. Each fold starts from
//!   nothing, so every machine reaches that same revised state.

use crate::claims::check_glob;
use chrono::{DateTime, Duration, Utc};
use hl_core::{
    Claim, ClaimId, Digest, Footprint, Loop, LoopAction, LoopId, LoopOp, MachineId, Member, Post,
    Presence, RequestId, Role, SessionId, WorktreeId,
};
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;

/// How far ahead of this machine's clock an operation may be dated and still count now.
pub const MAX_SKEW: Duration = Duration::minutes(10);
/// The longest a claim lasts, whatever it asks for.
pub const CLAIM_LIMIT: Duration = Duration::days(7);
const PRESENCE_LASTS: Duration = Duration::minutes(30);
const FOOTPRINT_LASTS: Duration = Duration::days(3);
const DIGEST_LASTS: Duration = Duration::days(7);

const MAX_NAME: usize = 100;
const MAX_BRIEF: usize = 8_000;
const MAX_NOTE: usize = 500;
const MAX_POST: usize = 4_000;
const MAX_GLOBS: usize = 64;
const MAX_MENTIONS: usize = 64;
const MAX_ITEMS: usize = 200;
const MAX_ITEM: usize = 2_000;
const MAX_RANGES: usize = 1_000;
const MAX_PATH: usize = 1_024;

/// Why an operation does not count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    UnknownLoop,
    Exists,
    NotAMember,
    Needs(Role),
    LastAdmin,
    /// The other admin has been one for longer.
    Senior,
    UnknownMember,
    /// It speaks for another machine, or changes what another machine made.
    NotYours,
    UnknownClaim,
    Malformed(&'static str),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnknownLoop => "this loop does not exist",
            Self::Exists => "this already exists",
            Self::NotAMember => "this machine is not in the loop",
            Self::Needs(Role::Admin) => "only an admin of the loop can do this",
            Self::Needs(Role::Editor) => "only an editor or admin of the loop can do this",
            Self::Needs(_) => "viewers of the loop cannot do this; ask an admin for another role",
            Self::LastAdmin => "a loop needs an admin; make someone else an admin first",
            Self::Senior => "only someone who has been an admin for longer can do this",
            Self::UnknownMember => "that machine is not in the loop",
            Self::NotYours => "only the machine that made this can change it",
            Self::UnknownClaim => "this claim has ended or never existed",
            Self::Malformed(reason) => reason,
        })
    }
}

/// The least role an operation needs. Agents act as participants whatever the role of their
/// machine, so an operation made for one may not need more than that.
pub fn needs(action: &LoopAction) -> Role {
    match action {
        LoopAction::Create { .. }
        | LoopAction::SetMember { .. }
        | LoopAction::RemoveMember { .. } => Role::Admin,
        LoopAction::Edit { .. } => Role::Editor,
        LoopAction::Claim(_)
        | LoopAction::Release { .. }
        | LoopAction::Post(_)
        | LoopAction::Digest(_)
        | LoopAction::Footprint(_)
        | LoopAction::Presence(_) => Role::Participant,
    }
}

/// Names a change to the loop itself, by its content, so that it cannot be swapped for another
/// one with the same request. `None` for what a participant may do.
fn change_id(op: &LoopOp) -> Option<String> {
    if needs(&op.action) <= Role::Participant {
        return None;
    }
    let digest = Sha256::digest(serde_json::to_vec(op).unwrap_or_default());
    Some(
        digest[..16]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    )
}

/// The order every machine applies operations in.
pub fn order(op: &LoopOp) -> (DateTime<Utc>, &RequestId, MachineId) {
    (op.at, &op.request, op.machine)
}

/// Frequent operations replace each other: only the last one with the same slot counts.
pub fn slot(op: &LoopOp) -> Option<String> {
    let (kind, thread, rest) = match &op.action {
        LoopAction::Digest(digest) => ("digest", digest.thread, String::new()),
        LoopAction::Footprint(print) => (
            "footprint",
            print.thread,
            format!("{} {}", print.worktree, print.path),
        ),
        LoopAction::Presence(presence) => ("presence", presence.thread, presence.path.clone()),
        _ => return None,
    };
    Some(format!(
        "{kind} {} {} {thread} {rest}",
        op.loop_id, op.machine
    ))
}

/// Whether an operation counts at `now`: it is not from the future, and not so old that it may
/// have been deleted.
pub fn is_current(op: &LoopOp, now: DateTime<Utc>) -> bool {
    let lasts = match op.action {
        LoopAction::Digest(_) => DIGEST_LASTS,
        LoopAction::Footprint(_) => FOOTPRINT_LASTS,
        LoopAction::Presence(_) => PRESENCE_LASTS,
        _ => return op.at <= now + MAX_SKEW,
    };
    op.at <= now + MAX_SKEW && op.at + lasts > now
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoopState {
    pub info: Loop,
    pub creator: MachineId,
    /// Kept by machine as well as by thread, so that no machine can replace what another one
    /// says about its own thread.
    pub digests: BTreeMap<(MachineId, SessionId), Digest>,
    pub footprints: BTreeMap<(MachineId, SessionId, WorktreeId, String), Footprint>,
    pub presence: BTreeMap<(MachineId, SessionId, String), Presence>,
    pub posts: Vec<Post>,
    /// Includes claims that have expired since the last fold. Use `claims`.
    all_claims: Vec<Claim>,
    /// The place of everyone who was ever an admin, in the order they last became one.
    since: BTreeMap<MachineId, usize>,
    /// The `change_id` of what each machine changed about the loop.
    changes: BTreeMap<MachineId, BTreeSet<String>>,
    /// The same, for changes that a removal leaves out.
    left_out: BTreeMap<MachineId, BTreeSet<String>>,
    /// When the last operation was made. New ones must be dated later to count after it.
    pub latest: DateTime<Utc>,
}

impl LoopState {
    pub fn role(&self, machine: MachineId) -> Option<Role> {
        self.member(machine).map(|member| member.role)
    }

    pub fn member(&self, machine: MachineId) -> Option<&Member> {
        self.info
            .members
            .iter()
            .find(|member| member.machine == machine)
    }

    pub fn claims(&self, now: DateTime<Utc>) -> impl Iterator<Item = &Claim> {
        self.all_claims
            .iter()
            .filter(move |claim| claim.expires_at > now)
    }

    /// The latest digest of a thread, whichever machine it runs on.
    pub fn digest(&self, thread: SessionId) -> Option<&Digest> {
        self.digests
            .iter()
            .filter(|((_, id), _)| *id == thread)
            .map(|(_, digest)| digest)
            .max_by_key(|digest| digest.updated_at)
    }

    /// The changes to the loop that `machine` made, for whoever removes it or lowers its role.
    pub fn changes_by(&self, machine: MachineId) -> Vec<String> {
        let changes = self.changes.get(&machine).into_iter().flatten();
        changes.cloned().collect()
    }

    /// Whether `by` became an admin before `machine` did, or `machine` never was one.
    fn is_senior(&self, by: MachineId, machine: MachineId) -> bool {
        match (self.since.get(&by), self.since.get(&machine)) {
            (Some(by), Some(machine)) => by < machine,
            (by, None) => by.is_some(),
            (None, Some(_)) => false,
        }
    }

    /// Whether `by` may take the role of admin away from `machine`.
    fn may_lower(&self, by: MachineId, machine: MachineId) -> Result<(), Refused> {
        if self.role(machine) != Some(Role::Admin) {
            return Ok(());
        }
        let is_admin = |member: &&Member| member.role == Role::Admin;
        if self.info.members.iter().filter(is_admin).count() == 1 {
            return Err(Refused::LastAdmin);
        }
        if by != machine && !self.is_senior(by, machine) {
            return Err(Refused::Senior);
        }
        Ok(())
    }

    /// Adds the changes by `machine` that `by` had not seen when removing or lowering it.
    /// `machine` may have left already, because that can be one of those changes.
    fn add_unseen(
        &self,
        by: MachineId,
        machine: MachineId,
        seen: Option<&Vec<String>>,
        unseen: &mut HashSet<String>,
    ) {
        let Some(seen) = seen else { return };
        if by == machine || !self.is_senior(by, machine) {
            return;
        }
        let seen: HashSet<&String> = seen.iter().collect();
        for all in [&self.changes, &self.left_out] {
            let changes = all.get(&machine).into_iter().flatten();
            unseen.extend(changes.filter(|id| !seen.contains(id)).cloned());
        }
    }

    /// Adds to `unseen` the changes that this one shows should never have counted, even if it
    /// is refused for now.
    fn apply(&mut self, op: &LoopOp, unseen: &mut HashSet<String>) -> Result<(), Refused> {
        let role = self.role(op.machine).ok_or(Refused::NotAMember)?;
        let leaving =
            matches!(op.action, LoopAction::RemoveMember { machine, .. } if machine == op.machine);
        let needed = needs(&op.action);
        if role < needed && !leaving {
            return Err(Refused::Needs(needed));
        }
        match &op.action {
            LoopAction::Create { .. } => return Err(Refused::Exists),
            LoopAction::Edit { name, brief } => {
                if let Some(name) = name {
                    self.info.name.clone_from(name);
                }
                if let Some(brief) = brief {
                    self.info.brief.clone_from(brief);
                }
            }
            LoopAction::SetMember { member, seen } => {
                self.add_unseen(op.machine, member.machine, seen.as_ref(), unseen);
                let was_admin = self.role(member.machine) == Some(Role::Admin);
                let known = self
                    .info
                    .members
                    .iter()
                    .position(|known| known.machine == member.machine);
                match known {
                    Some(index) => {
                        if member.role != Role::Admin {
                            self.may_lower(op.machine, member.machine)?;
                        }
                        self.info.members[index] = member.clone();
                    }
                    None => self.info.members.push(member.clone()),
                }
                if member.role == Role::Admin && !was_admin {
                    let next = self.since.values().max().map_or(0, |last| last + 1);
                    self.since.insert(member.machine, next);
                }
            }
            LoopAction::RemoveMember { machine, seen } => {
                self.add_unseen(op.machine, *machine, seen.as_ref(), unseen);
                self.role(*machine).ok_or(Refused::UnknownMember)?;
                self.may_lower(op.machine, *machine)?;
                self.info
                    .members
                    .retain(|member| member.machine != *machine);
                self.all_claims.retain(|claim| claim.machine != *machine);
                self.digests.retain(|(owner, _), _| owner != machine);
                self.footprints
                    .retain(|(owner, _, _, _), _| owner != machine);
                self.presence.retain(|(owner, _, _), _| owner != machine);
            }
            LoopAction::Claim(claim) => {
                if claim.machine != op.machine {
                    return Err(Refused::NotYours);
                }
                let mut claim = claim.clone();
                claim.expires_at = claim.expires_at.min(op.at + CLAIM_LIMIT);
                match self
                    .all_claims
                    .iter_mut()
                    .find(|known| known.id == claim.id)
                {
                    Some(known) if known.machine != op.machine => return Err(Refused::NotYours),
                    Some(known) => *known = claim,
                    None => self.all_claims.push(claim),
                }
            }
            LoopAction::Release { claim } => {
                let index = self.claim_index(*claim).ok_or(Refused::UnknownClaim)?;
                if self.all_claims[index].machine != op.machine {
                    return Err(Refused::NotYours);
                }
                self.all_claims.remove(index);
            }
            LoopAction::Post(post) => {
                if post.machine != op.machine {
                    return Err(Refused::NotYours);
                }
                if self.posts.iter().any(|known| known.id == post.id) {
                    return Err(Refused::Exists);
                }
                self.posts.push(Post {
                    at: op.at,
                    ..post.clone()
                });
            }
            LoopAction::Digest(digest) => {
                let key = (op.machine, digest.thread);
                // A digest that says nothing takes the thread out of the loop.
                if digest.title.is_empty() {
                    self.digests.remove(&key);
                } else {
                    let updated_at = digest.updated_at.min(op.at);
                    self.digests.insert(
                        key,
                        Digest {
                            updated_at,
                            ..digest.clone()
                        },
                    );
                }
            }
            LoopAction::Footprint(print) => {
                let key = (op.machine, print.thread, print.worktree, print.path.clone());
                if print.lines.is_empty() {
                    self.footprints.remove(&key);
                } else {
                    let at = print.at.min(op.at);
                    self.footprints.insert(
                        key,
                        Footprint {
                            at,
                            ..print.clone()
                        },
                    );
                }
            }
            LoopAction::Presence(presence) => {
                let at = presence.at.min(op.at);
                self.presence.insert(
                    (op.machine, presence.thread, presence.path.clone()),
                    Presence {
                        at,
                        ..presence.clone()
                    },
                );
            }
        }
        if let Some(id) = change_id(op) {
            self.changes.entry(op.machine).or_default().insert(id);
        }
        Ok(())
    }

    fn claim_index(&self, id: ClaimId) -> Option<usize> {
        self.all_claims.iter().position(|claim| claim.id == id)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub loops: BTreeMap<LoopId, LoopState>,
}

impl State {
    pub fn fold<'a>(ops: impl IntoIterator<Item = &'a LoopOp>, now: DateTime<Utc>) -> Self {
        let mut ops: Vec<&LoopOp> = ops.into_iter().filter(|op| is_current(op, now)).collect();
        ops.sort_by(|a, b| order(a).cmp(&order(b)));
        ops.dedup_by(|a, b| order(a) == order(b));
        let slots: Vec<Option<String>> = ops.iter().map(|op| slot(op)).collect();
        let last: HashMap<&str, usize> = slots
            .iter()
            .enumerate()
            .filter_map(|(index, slot)| Some((slot.as_deref()?, index)))
            .collect();
        let ids: Vec<Option<String>> = ops.iter().map(|op| change_id(op)).collect();
        let authors: HashSet<MachineId> = ops
            .iter()
            .zip(&ids)
            .filter_map(|(op, id)| id.as_ref().map(|_| op.machine))
            .collect();
        // A removal can leave out another removal, and so bring back what that one left out.
        // Repeat until nothing changes. Only a more senior admin can leave out changes, so each
        // round settles those of at least one more admin. The limit makes sure that this ends:
        // after it, nothing is brought back.
        let limit = 2 * authors.len() + 2;
        let mut void: HashSet<String> = HashSet::new();
        for round in 0.. {
            let mut state = Self::default();
            let mut unseen = HashSet::new();
            for (index, op) in ops.iter().enumerate() {
                let replaced = slots[index]
                    .as_deref()
                    .is_some_and(|slot| last[slot] != index);
                if replaced {
                    continue;
                }
                if let Some(id) = ids[index].as_ref().filter(|id| void.contains(*id)) {
                    if let Some(known) = state.loops.get_mut(&op.loop_id) {
                        let left_out = known.left_out.entry(op.machine).or_default();
                        left_out.insert(id.clone());
                    }
                    continue;
                }
                // An operation that is not allowed is skipped on every machine alike.
                let _ = state.step(op, &mut unseen);
            }
            if round >= limit {
                unseen.extend(void.iter().cloned());
            }
            if unseen == void {
                return state;
            }
            void = unseen;
        }
        unreachable!("the rounds end only by returning")
    }

    /// Applies one operation that comes after all the others. Changes nothing if refused.
    pub fn apply(&mut self, op: &LoopOp) -> Result<(), Refused> {
        self.step(op, &mut HashSet::new())
    }

    fn step(&mut self, op: &LoopOp, unseen: &mut HashSet<String>) -> Result<(), Refused> {
        check(&op.action)?;
        let result = match (&op.action, self.loops.get_mut(&op.loop_id)) {
            (_, Some(known)) => known.apply(op, unseen),
            (LoopAction::Create { repo, name, brief }, None) => {
                self.loops.insert(
                    op.loop_id,
                    LoopState {
                        info: Loop {
                            id: op.loop_id,
                            repo: *repo,
                            name: name.clone(),
                            brief: brief.clone(),
                            members: vec![Member {
                                machine: op.machine,
                                // The creator adds its own name right after.
                                name: "the creator".into(),
                                role: Role::Admin,
                            }],
                        },
                        creator: op.machine,
                        digests: BTreeMap::new(),
                        footprints: BTreeMap::new(),
                        presence: BTreeMap::new(),
                        posts: Vec::new(),
                        all_claims: Vec::new(),
                        since: BTreeMap::from([(op.machine, 0)]),
                        changes: BTreeMap::new(),
                        left_out: BTreeMap::new(),
                        latest: op.at,
                    },
                );
                Ok(())
            }
            (_, None) => Err(Refused::UnknownLoop),
        };
        if let Some(known) = self.loops.get_mut(&op.loop_id) {
            known.latest = known.latest.max(op.at);
        }
        result
    }

    /// The date for a new operation: now, or just after the last one if that machine's clock
    /// is ahead. Otherwise a reply could sort before the message it answers.
    pub fn next_time(&self, id: LoopId, now: DateTime<Utc>) -> DateTime<Utc> {
        let whole = |at: DateTime<Utc>| {
            DateTime::from_timestamp_millis(at.timestamp_millis()).unwrap_or(at)
        };
        match self.loops.get(&id) {
            Some(known) => whole(now).max(whole(known.latest) + Duration::milliseconds(1)),
            None => whole(now),
        }
    }
}

/// Whether a repo-relative path from another machine is safe to show, compare, and look up.
pub fn is_safe_path(path: &str) -> bool {
    path.len() <= MAX_PATH
        && path.as_bytes().get(1) != Some(&b':')
        && !path.contains(|c: char| c == '\\' || c.is_control())
        // Windows ignores trailing dots and spaces, so `.. ` also leads out of the folder.
        && path
            .split('/')
            .all(|part| !part.trim_matches(['.', ' ']).is_empty())
}

/// Refuses operations that are malformed or too large, whoever made them.
pub fn check(action: &LoopAction) -> Result<(), Refused> {
    let limit = |text: &str, most: usize, reason| {
        if text.len() > most * 4 || text.chars().count() > most {
            Err(Refused::Malformed(reason))
        } else {
            Ok(())
        }
    };
    let name = |text: &str| {
        if text.trim().is_empty() {
            return Err(Refused::Malformed("a name is missing"));
        }
        limit(text, MAX_NAME, "this name is too long")
    };
    let path = |path: &str| {
        if is_safe_path(path) {
            Ok(())
        } else {
            Err(Refused::Malformed(
                "a path is not relative to the repository",
            ))
        }
    };
    // How many there are has no limit. Whoever is to be removed decides that.
    let listed = |seen: Option<&Vec<String>>| {
        let valid = |id: &String| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit());
        if seen.is_none_or(|seen| seen.iter().all(valid)) {
            Ok(())
        } else {
            Err(Refused::Malformed("this list of changes is not valid"))
        }
    };
    match action {
        LoopAction::Create {
            name: text, brief, ..
        } => {
            name(text)?;
            limit(brief, MAX_BRIEF, "this brief is too long")
        }
        LoopAction::Edit { name: text, brief } => {
            text.as_deref().map_or(Ok(()), name)?;
            brief.as_deref().map_or(Ok(()), |brief| {
                limit(brief, MAX_BRIEF, "this brief is too long")
            })
        }
        LoopAction::SetMember { member, seen } => {
            name(&member.name)?;
            listed(seen.as_ref())
        }
        LoopAction::RemoveMember { seen, .. } => listed(seen.as_ref()),
        LoopAction::Release { .. } => Ok(()),
        LoopAction::Claim(claim) => {
            if claim.globs.is_empty() {
                return Err(Refused::Malformed("a claim needs at least one path"));
            }
            if claim.globs.len() > MAX_GLOBS {
                return Err(Refused::Malformed("a claim has too many paths"));
            }
            claim.globs.iter().try_for_each(|glob| check_glob(glob))?;
            limit(&claim.note, MAX_NOTE, "this note is too long")
        }
        LoopAction::Post(post) => {
            if post.text.trim().is_empty() {
                return Err(Refused::Malformed("this message is empty"));
            }
            if post.to.len() > MAX_MENTIONS {
                return Err(Refused::Malformed("this message names too many people"));
            }
            limit(&post.text, MAX_POST, "this message is too long")
        }
        LoopAction::Digest(digest) => {
            let long = "this digest is too long";
            if digest.plan.len() > MAX_ITEMS || digest.files.len() > MAX_ITEMS {
                return Err(Refused::Malformed(long));
            }
            let summary = digest.summary.as_deref().unwrap_or("");
            [digest.title.as_str(), &digest.goal, summary]
                .into_iter()
                .chain(digest.plan.iter().map(String::as_str))
                .try_for_each(|text| limit(text, MAX_ITEM, long))?;
            digest.files.iter().try_for_each(|file| path(file))
        }
        LoopAction::Footprint(print) => {
            path(&print.path)?;
            let commit = print.merge_base.as_deref().unwrap_or("");
            if commit.len() > 64 || !commit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(Refused::Malformed("this commit ID is not valid"));
            }
            // An insertion ends one line before it starts.
            let valid = |(first, last): &(u32, u32)| *first >= 1 && *last >= *first - 1;
            if print.lines.len() > MAX_RANGES || !print.lines.iter().all(valid) {
                return Err(Refused::Malformed("these line ranges are not valid"));
            }
            Ok(())
        }
        LoopAction::Presence(presence) => path(&presence.path),
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use hl_core::{ActivityKind, PostId, RepoId};

    pub const LOOP: LoopId = LoopId::from_u128(1);
    pub const REPO: RepoId = RepoId::from_u128(2);
    pub const ANA: MachineId = MachineId::from_u128(10);
    pub const SAM: MachineId = MachineId::from_u128(11);

    pub fn time(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_797_847_200 + seconds, 0).unwrap()
    }

    /// An operation whose request names its time, so that each one is unique.
    pub fn op(machine: MachineId, seconds: i64, action: LoopAction) -> LoopOp {
        LoopOp {
            request: RequestId::new(format!("{machine}-{seconds}")),
            loop_id: LOOP,
            machine,
            at: time(seconds),
            action,
        }
    }

    pub fn member(machine: MachineId, name: &str, role: Role) -> LoopAction {
        LoopAction::SetMember {
            member: Member {
                machine,
                name: name.into(),
                role,
            },
            seen: None,
        }
    }

    pub fn remove(machine: MachineId) -> LoopAction {
        LoopAction::RemoveMember {
            machine,
            seen: None,
        }
    }

    pub fn claim(machine: MachineId, thread: u128, glob: &str, until: i64) -> LoopAction {
        LoopAction::Claim(Claim {
            id: ClaimId::from_u128(thread),
            thread: SessionId::from_u128(thread),
            machine,
            globs: vec![glob.into()],
            note: "moving sessions".into(),
            expires_at: time(until),
        })
    }

    pub fn post(machine: MachineId, id: u128, text: &str) -> LoopAction {
        LoopAction::Post(Post {
            id: PostId::from_u128(id),
            machine,
            thread: None,
            text: text.into(),
            to: Vec::new(),
            at: time(0),
        })
    }

    pub fn digest(thread: u128, title: &str, goal: &str) -> LoopAction {
        LoopAction::Digest(Digest {
            thread: SessionId::from_u128(thread),
            title: title.into(),
            goal: goal.into(),
            plan: Vec::new(),
            files: Vec::new(),
            summary: None,
            updated_at: time(0),
        })
    }

    pub fn print(thread: u128, path: &str, lines: &[(u32, u32)], at: i64) -> LoopAction {
        LoopAction::Footprint(Footprint {
            thread: SessionId::from_u128(thread),
            worktree: WorktreeId::from_u128(thread),
            path: path.into(),
            merge_base: Some("abc123".into()),
            lines: lines.to_vec(),
            at: time(at),
        })
    }

    pub fn reads(thread: u128, path: &str, at: i64) -> LoopAction {
        LoopAction::Presence(Presence {
            thread: SessionId::from_u128(thread),
            path: path.into(),
            kind: ActivityKind::Reading,
            at: time(at),
        })
    }

    /// A loop made by Ana, with Sam as a participant.
    pub fn pair() -> Vec<LoopOp> {
        vec![
            op(
                ANA,
                0,
                LoopAction::Create {
                    repo: REPO,
                    name: "Sessions".into(),
                    brief: "Move sessions to Redis".into(),
                },
            ),
            op(ANA, 1, member(ANA, "Ana", Role::Admin)),
            op(ANA, 2, member(SAM, "Sam", Role::Participant)),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    fn only(state: &State) -> &LoopState {
        &state.loops[&LOOP]
    }

    #[test]
    fn any_arrival_order_with_duplicates_gives_the_same_state() {
        let mut ops = pair();
        ops.extend([
            op(SAM, 3, claim(SAM, 1, "src/auth/**", 5_000)),
            op(SAM, 4, print(1, "src/auth/a.rs", &[(1, 2)], 4)),
            op(SAM, 5, print(1, "src/auth/a.rs", &[(4, 9)], 5)),
            op(SAM, 6, digest(1, "Auth", "first")),
            op(ANA, 7, member(SAM, "Sam", Role::Viewer)),
            // Refused, and in the slot of a digest that was allowed.
            op(SAM, 8, digest(1, "Auth", "second")),
            op(SAM, 9, post(SAM, 1, "ignored")),
            op(ANA, 10, member(SAM, "Sam", Role::Editor)),
            op(
                SAM,
                11,
                LoopAction::Edit {
                    name: None,
                    brief: Some("New brief".into()),
                },
            ),
            op(ANA, 12, post(ANA, 2, "hello")),
        ]);
        let now = time(60);
        let expected = State::fold(&ops, now);
        assert_eq!(only(&expected).info.brief, "New brief");
        assert_eq!(only(&expected).posts.len(), 1);
        assert_eq!(
            only(&expected).footprints.values().next().unwrap().lines,
            [(4, 9)]
        );

        // A small generator is enough to try many orders.
        let mut seed = 7u64;
        let mut next = |bound: usize| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % bound
        };
        for _ in 0..200 {
            let mut shuffled = ops.clone();
            for _ in 0..5 {
                shuffled.push(ops[next(ops.len())].clone());
            }
            for index in (1..shuffled.len()).rev() {
                shuffled.swap(index, next(index + 1));
            }
            assert_eq!(State::fold(&shuffled, now), expected);

            // A machine that keeps one operation per slot reaches the same state.
            let mut kept: HashMap<String, LoopOp> = HashMap::new();
            for op in shuffled {
                let key = slot(&op).unwrap_or_else(|| op.request.to_string());
                let newer = kept.get(&key).is_none_or(|old| order(old) < order(&op));
                if newer {
                    kept.insert(key, op);
                }
            }
            assert_eq!(State::fold(kept.values(), now), expected);
        }
    }

    #[test]
    fn roles_decide_what_counts() {
        let mut state = State::fold(&pair(), time(60));
        let edit = LoopAction::Edit {
            name: Some("Mine".into()),
            brief: None,
        };
        assert_eq!(
            state.apply(&op(SAM, 3, edit.clone())),
            Err(Refused::Needs(Role::Editor))
        );
        assert_eq!(
            state.apply(&op(SAM, 4, member(SAM, "Sam", Role::Admin))),
            Err(Refused::Needs(Role::Admin))
        );
        assert_eq!(
            state.apply(&op(ANA, 5, member(ANA, "Ana", Role::Viewer))),
            Err(Refused::LastAdmin)
        );
        let leave = remove;
        assert_eq!(
            state.apply(&op(ANA, 6, leave(ANA))),
            Err(Refused::LastAdmin)
        );
        assert_eq!(
            state.apply(&op(SAM, 7, claim(ANA, 1, "src/**", 5_000))),
            Err(Refused::NotYours)
        );
        let stranger = MachineId::from_u128(99);
        assert_eq!(
            state.apply(&op(stranger, 8, post(stranger, 1, "hi"))),
            Err(Refused::NotAMember)
        );
        // Anyone may leave, and takes their claims along.
        state
            .apply(&op(SAM, 9, claim(SAM, 1, "src/**", 5_000)))
            .unwrap();
        state.apply(&op(SAM, 10, leave(SAM))).unwrap();
        assert_eq!(only(&state).claims(time(60)).count(), 0);
        assert_eq!(only(&state).role(SAM), None);
    }

    #[test]
    fn a_late_operation_changes_what_later_ones_could_do() {
        let mut ops = pair();
        ops.push(op(SAM, 20, post(SAM, 1, "hi")));
        assert_eq!(only(&State::fold(&ops, time(60))).posts.len(), 1);
        ops.push(op(ANA, 10, remove(SAM)));
        assert_eq!(only(&State::fold(&ops, time(60))).posts.len(), 0);
    }

    #[test]
    fn a_clock_far_ahead_does_not_win() {
        let mut ops = pair();
        let year = 365 * 24 * 3_600;
        ops.push(op(SAM, year, digest(1, "From the future", "")));
        ops.push(op(SAM, 5, digest(1, "Now", "")));
        let thread = SessionId::from_u128(1);
        let title = |now| {
            let state = State::fold(&ops, now);
            only(&state).digest(thread).unwrap().title.clone()
        };
        assert_eq!(title(time(60)), "Now");
        assert_eq!(title(time(year)), "From the future");
    }

    #[test]
    fn a_reply_is_dated_after_what_it_answers() {
        let mut state = State::fold(&pair(), time(0));
        // Sam's clock is two minutes ahead of ours.
        state
            .apply(&op(SAM, 120, post(SAM, 1, "question")))
            .unwrap();
        assert!(state.next_time(LOOP, time(5)) > time(120));
        assert_eq!(state.next_time(LOOP, time(500)), time(500));
    }

    #[test]
    fn unsafe_paths_are_refused() {
        for path in [
            "/etc/passwd",
            "../up",
            "a/../b",
            r"a\b",
            "C:/x",
            "a//b",
            "",
            "a\nb",
        ] {
            assert_eq!(
                check(&print(1, path, &[(1, 1)], 0)),
                Err(Refused::Malformed(
                    "a path is not relative to the repository"
                )),
                "{path:?}"
            );
        }
        assert_eq!(check(&print(1, "src/[id]/a b.tsx", &[(3, 2)], 0)), Ok(()));
    }
}

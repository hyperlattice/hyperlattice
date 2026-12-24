//! Which threads are about to collide.
//!
//! A footprint says that a thread changed a file; nothing else counts as a write. Warnings are
//! derived, so machines with the same state show the same ones, with the same IDs.

use crate::claims::{covers, may_cover, starts};
use crate::state::LoopState;
use chrono::{DateTime, Duration, Utc};
use globset::GlobSet;
use hl_core::{
    ActivityKind, Claim, Footprint, Hunk, MachineId, Presence, SessionId, Warning, WarningKind,
};
use std::collections::HashMap;
use std::ops::Range;

/// How long a read makes a thread depend on what the file said.
const READ_WINDOW: Duration = Duration::minutes(15);
/// A change older than this no longer warns. Its thread is most likely done, and the rest is
/// an ordinary merge.
const CHANGE_WINDOW: Duration = Duration::days(3);
/// Threads in one worktree see each other's edits at once, so they only collide while both
/// are at it. Without this, every new thread would collide with the one before it.
const TOGETHER: Duration = Duration::minutes(30);

/// One group of changed lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    /// First and last line replaced, as in `Footprint`.
    pub replaced: (u32, u32),
    /// The lines that are there now, counted from 1. Empty for a deletion.
    pub now: Range<u32>,
}

/// The changed lines of a diff, without the context around them.
pub fn runs(hunks: &[Hunk]) -> Vec<Run> {
    // Diffs number an empty side by the line before it.
    let start = |start: u32, lines: u32| if lines == 0 { start + 1 } else { start };
    let mut runs = Vec::new();
    for hunk in hunks {
        let mut old = start(hunk.old_start, hunk.old_lines);
        let mut new = start(hunk.new_start, hunk.new_lines);
        let mut from = (old, new);
        for sign in hunk
            .lines
            .iter()
            .map(|line| line.as_bytes().first())
            .chain([None])
        {
            match sign {
                Some(b'-') => old += 1,
                Some(b'+') => new += 1,
                _ => {
                    if from != (old, new) {
                        runs.push(Run {
                            replaced: (from.0, old - 1),
                            now: from.1..new,
                        });
                    }
                    old += 1;
                    new += 1;
                    from = (old, new);
                }
            }
        }
    }
    runs
}

/// Whether two ranges of replaced lines meet. An insertion lies between two lines, so it meets
/// a change to either of them and another insertion at the same place.
fn lines_meet(a: (u32, u32), b: (u32, u32)) -> bool {
    // As positions between lines: line 5 is from 4 to 5, and an insertion after it is 5 to 5.
    let (a, b) = ((a.0 - 1, a.1), (b.0 - 1, b.1));
    if a.0 == a.1 || b.0 == b.1 {
        a.0 <= b.1 && b.0 <= a.1
    } else {
        a.0 < b.1 && b.0 < a.1
    }
}

fn same_lines(a: &Footprint, b: &Footprint) -> bool {
    a.merge_base.is_some()
        && a.merge_base == b.merge_base
        && a.lines
            .iter()
            .any(|a| b.lines.iter().any(|b| lines_meet(*a, *b)))
}

/// Ranks kinds of the same severity: a claim says more about intent than a shared file.
fn rank(kind: WarningKind) -> u8 {
    match kind {
        WarningKind::Lines => 3,
        WarningKind::Claim => 2,
        WarningKind::File => 1,
        WarningKind::Read => 0,
    }
}

fn warning(
    kind: WarningKind,
    writer: &Footprint,
    other: SessionId,
    claim: Option<&Claim>,
    at: DateTime<Utc>,
) -> Warning {
    // Both threads change the file in the first two kinds, so who came last does not matter.
    let (first, second, name) = match kind {
        WarningKind::Lines => (writer.thread.min(other), writer.thread.max(other), "lines"),
        WarningKind::File => (writer.thread.min(other), writer.thread.max(other), "file"),
        WarningKind::Claim => (writer.thread, other, "claim"),
        WarningKind::Read => (writer.thread, other, "read"),
    };
    Warning {
        id: format!("{name}:{first}:{second}:{}", writer.path),
        kind,
        severity: kind.severity(),
        path: writer.path.clone(),
        thread: writer.thread,
        other,
        claim: claim.map(|claim| claim.id),
        at,
    }
}

struct Board<'a> {
    claims: Vec<(&'a Claim, Vec<&'a str>, GlobSet)>,
    prints: HashMap<&'a str, Vec<&'a Footprint>>,
    readers: HashMap<&'a str, Vec<&'a Presence>>,
}

impl<'a> Board<'a> {
    /// What concerns `only`, or every path. An agent asks before each write, and most claims
    /// are about other files, so only the ones that could matter are compiled.
    fn new(state: &'a LoopState, now: DateTime<Utc>, only: Option<&str>) -> Self {
        let wanted = |path: &str| only.is_none_or(|only| only == path);
        let mut prints: HashMap<&str, Vec<&Footprint>> = HashMap::new();
        for print in state.footprints.values() {
            if wanted(&print.path) && now - print.at < CHANGE_WINDOW {
                prints.entry(&print.path).or_default().push(print);
            }
        }
        let mut readers: HashMap<&str, Vec<&Presence>> = HashMap::new();
        for presence in state.presence.values() {
            if wanted(&presence.path)
                && presence.kind == ActivityKind::Reading
                && now - presence.at < READ_WINDOW
            {
                readers.entry(&presence.path).or_default().push(presence);
            }
        }
        Self {
            claims: state
                .claims(now)
                .map(|claim| (claim, starts(&claim.globs)))
                .filter(|(_, starts)| only.is_none_or(|path| may_cover(starts, path)))
                .map(|(claim, starts)| (claim, starts, covers(&claim.globs)))
                .collect(),
            prints,
            readers,
        }
    }

    /// Everything a change runs into.
    fn against(&self, writer: &Footprint) -> Vec<Warning> {
        let path = writer.path.as_str();
        let mut found = Vec::new();
        for other in self.prints.get(path).into_iter().flatten() {
            let apart = (writer.at - other.at).abs();
            if other.thread == writer.thread
                || (other.worktree == writer.worktree && apart > TOGETHER)
            {
                continue;
            }
            let kind = if same_lines(writer, other) {
                WarningKind::Lines
            } else {
                WarningKind::File
            };
            let at = writer.at.max(other.at);
            found.push(warning(kind, writer, other.thread, None, at));
        }
        for (claim, starts, globs) in &self.claims {
            if claim.thread != writer.thread && may_cover(starts, path) && globs.is_match(path) {
                let kind = WarningKind::Claim;
                found.push(warning(kind, writer, claim.thread, Some(claim), writer.at));
            }
        }
        for presence in self.readers.get(path).into_iter().flatten() {
            if presence.thread != writer.thread && writer.at >= presence.at {
                let kind = WarningKind::Read;
                found.push(warning(kind, writer, presence.thread, None, writer.at));
            }
        }
        found
    }
}

/// Keeps the strongest warning for each pair of threads and path, the most recent first.
fn strongest(found: Vec<Warning>) -> Vec<Warning> {
    let mut kept: HashMap<(SessionId, SessionId, String), Warning> = HashMap::new();
    for warning in found {
        let pair = (
            warning.thread.min(warning.other),
            warning.thread.max(warning.other),
            warning.path.clone(),
        );
        // The last part only makes the choice the same on every machine.
        let weight = |warning: &Warning| (rank(warning.kind), warning.at, warning.thread);
        match kept.get(&pair) {
            Some(known) if weight(known) >= weight(&warning) => {}
            _ => {
                kept.insert(pair, warning);
            }
        }
    }
    let mut warnings: Vec<Warning> = kept.into_values().collect();
    warnings.sort_by(|a, b| {
        (b.severity, b.at)
            .cmp(&(a.severity, a.at))
            .then_with(|| a.id.cmp(&b.id))
    });
    warnings
}

pub fn warnings(state: &LoopState, now: DateTime<Utc>) -> Vec<Warning> {
    let board = Board::new(state, now, None);
    let found = board
        .prints
        .values()
        .flatten()
        .flat_map(|print| board.against(print))
        .collect();
    strongest(found)
}

/// What `writer` would run into by changing its file now. Its lines may be empty when the
/// thread has not touched the file yet.
pub fn before_write(state: &LoopState, writer: &Footprint, now: DateTime<Utc>) -> Vec<Warning> {
    strongest(Board::new(state, now, Some(&writer.path)).against(writer))
}

/// Where `machine` and `thread` have changed `path`, whichever worktree that was in.
pub(crate) fn changed_by<'a>(
    state: &'a LoopState,
    path: &'a str,
) -> impl Iterator<Item = (MachineId, &'a Footprint)> {
    state
        .footprints
        .iter()
        .filter(move |((_, _, _, known), _)| known == path)
        .map(|((machine, ..), print)| (*machine, print))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::State;
    use crate::state::testing::*;
    use hl_core::{LoopAction, LoopOp, Role, Severity, WorktreeId};

    fn loop_with(more: Vec<LoopOp>) -> LoopState {
        let mut ops = pair();
        ops.extend(more);
        State::fold(&ops, time(60)).loops.remove(&LOOP).unwrap()
    }

    fn kinds(more: Vec<LoopOp>) -> Vec<WarningKind> {
        warnings(&loop_with(more), time(60))
            .iter()
            .map(|warning| warning.kind)
            .collect()
    }

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn runs_leave_out_context_and_number_insertions() {
        let hunk = Hunk {
            old_start: 2,
            old_lines: 5,
            new_start: 2,
            new_lines: 5,
            lines: lines(" b\n-c\n+C\n+c2\n d\n-e\n f"),
        };
        assert_eq!(
            runs(&[hunk]),
            [
                Run {
                    replaced: (3, 3),
                    now: 3..5
                },
                Run {
                    replaced: (5, 5),
                    now: 6..6
                },
            ]
        );
        let added = Hunk {
            old_start: 0,
            old_lines: 0,
            new_start: 1,
            new_lines: 2,
            lines: lines("+x\n+y"),
        };
        assert_eq!(
            runs(&[added]),
            [Run {
                replaced: (1, 0),
                now: 1..3
            }]
        );
    }

    #[test]
    fn insertions_meet_the_lines_beside_them() {
        let after_five = (6, 5);
        for other in [(5, 5), (6, 6), (6, 5), (1, 9)] {
            assert!(lines_meet(after_five, other), "{other:?}");
            assert!(lines_meet(other, after_five), "{other:?}");
        }
        for other in [(4, 4), (7, 7), (5, 4), (7, 6)] {
            assert!(!lines_meet(after_five, other), "{other:?}");
        }
        assert!(lines_meet((1, 3), (3, 4)));
        assert!(!lines_meet((1, 3), (4, 5)));
    }

    #[test]
    fn the_strongest_warning_of_a_pair_is_raised_once() {
        let state = loop_with(vec![
            op(SAM, 3, claim(SAM, 1, "src/**", 5_000)),
            op(SAM, 4, print(1, "src/a.rs", &[(1, 5)], 4)),
            op(SAM, 5, reads(1, "src/a.rs", 5)),
            op(ANA, 6, print(2, "src/a.rs", &[(5, 9)], 6)),
        ]);
        let found = warnings(&state, time(60));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].severity, Severity::High);
        assert_eq!(found[0].thread, SessionId::from_u128(2));

        // Asking before the next write gives the same warning.
        let own = state
            .footprints
            .values()
            .find(|print| print.thread == SessionId::from_u128(2))
            .unwrap();
        assert_eq!(before_write(&state, own, time(60))[0].id, found[0].id);
    }

    #[test]
    fn each_condition_has_its_own_kind() {
        let first = || op(SAM, 4, print(1, "a.rs", &[(1, 2)], 4));
        assert_eq!(
            kinds(vec![first(), op(ANA, 5, print(2, "a.rs", &[(8, 9)], 5))]),
            [WarningKind::File]
        );
        // Line numbers from different commits cannot be compared.
        let mut moved = op(ANA, 5, print(2, "a.rs", &[(1, 2)], 5));
        if let LoopAction::Footprint(print) = &mut moved.action {
            print.merge_base = Some("def456".into());
        }
        assert_eq!(kinds(vec![first(), moved]), [WarningKind::File]);
        assert_eq!(
            kinds(vec![op(ANA, 3, claim(ANA, 2, "*.rs", 5_000)), first()]),
            [WarningKind::Claim]
        );
        assert_eq!(
            kinds(vec![op(ANA, 3, reads(2, "a.rs", 3)), first()]),
            [WarningKind::Read]
        );
        // It read what the change left behind, so it knows.
        assert_eq!(kinds(vec![first(), op(ANA, 9, reads(2, "a.rs", 9))]), []);
        assert_eq!(
            kinds(vec![first(), op(ANA, 5, print(2, "b.rs", &[(1, 2)], 5))]),
            []
        );
    }

    #[test]
    fn threads_in_one_worktree_collide_only_while_both_work() {
        let shared = |thread, at| {
            let mut op = op(ANA, 10 + at, print(thread, "a.rs", &[(1, 2)], at));
            if let LoopAction::Footprint(print) = &mut op.action {
                print.worktree = WorktreeId::from_u128(7);
            }
            op
        };
        let mut ops = pair();
        ops.push(op(ANA, 3, member(ANA, "Ana", Role::Admin)));
        ops.extend([shared(1, 0), shared(2, 60)]);
        let count = |ops: &[LoopOp]| {
            let state = State::fold(ops, time(4_000));
            warnings(&state.loops[&LOOP], time(4_000)).len()
        };
        assert_eq!(count(&ops), 1);
        ops.pop();
        ops.push(shared(2, 3_600));
        assert_eq!(count(&ops), 0);
    }
}

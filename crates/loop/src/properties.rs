//! What must hold for any operations, claims and edits, not only for the examples in the other
//! tests.

use crate::claims::{may_cover, starts};
use crate::state::testing::*;
use crate::state::{LoopState, Refused, State, check, order, slot};
use crate::warnings::warnings;
use crate::{check_glob, covers, overlap};
use hl_core::{ClaimId, LoopAction, LoopOp, MachineId, Role};
use proptest::collection::vec;
use proptest::prelude::*;
use std::collections::{HashMap, HashSet};

const EVA: MachineId = MachineId::from_u128(12);

fn machine() -> impl Strategy<Value = MachineId> {
    prop_oneof![Just(ANA), Just(SAM), Just(EVA)]
}

fn role() -> impl Strategy<Value = Role> {
    prop_oneof![
        Just(Role::Viewer),
        Just(Role::Participant),
        Just(Role::Editor),
        Just(Role::Admin)
    ]
}

fn path() -> impl Strategy<Value = &'static str> {
    prop_oneof![Just("a.rs"), Just("src/a.rs"), Just("src/b.rs")]
}

fn action(by: MachineId, at: i64) -> impl Strategy<Value = LoopAction> {
    let thread = 1..4u128;
    let lines = vec((1..9u32, 0..4u32), 0..3).prop_map(|ranges| {
        ranges
            .into_iter()
            .map(|(first, len)| (first, first + len - 1))
            .collect::<Vec<_>>()
    });
    prop_oneof![
        3 => (machine(), role()).prop_map(|(machine, role)| member(machine, "Someone", role)),
        1 => machine().prop_map(remove),
        2 => (thread.clone(), prop_oneof![Just("src/**"), Just("*.rs")], 0..200i64)
            .prop_map(move |(thread, glob, lasts)| claim(by, thread, glob, at + lasts)),
        1 => thread.clone().prop_map(|id| LoopAction::Release { claim: ClaimId::from_u128(id) }),
        2 => (1..6u128).prop_map(move |id| post(by, id, "hello")),
        2 => (thread.clone(), prop_oneof![Just(""), Just("Auth"), Just("Users")])
            .prop_map(|(thread, title)| digest(thread, title, "goal")),
        3 => (thread.clone(), path(), lines)
            .prop_map(move |(thread, path, lines)| print(thread, path, &lines, at)),
        2 => (thread, path()).prop_map(move |(thread, path)| reads(thread, path, at)),
        1 => prop_oneof![Just("One"), Just("Two")].prop_map(|name| LoopAction::Edit {
            name: Some(name.into()),
            brief: None,
        }),
    ]
}

/// A loop with up to 40 more operations. Some are refused, and some have the same time.
fn history() -> impl Strategy<Value = Vec<LoopOp>> {
    let one = (machine(), 3..40i64)
        .prop_flat_map(|(by, at)| action(by, at).prop_map(move |action| (by, at, action)));
    vec(one, 0..40).prop_map(|more| {
        let mut ops = pair();
        for (index, (by, at, action)) in more.into_iter().enumerate() {
            let mut op = op(by, at, action);
            op.request = hl_core::RequestId::new(format!("r{index}"));
            ops.push(op);
        }
        ops
    })
}

fn only(state: &State) -> &LoopState {
    &state.loops[&LOOP]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, failure_persistence: None, ..Default::default() })]

    #[test]
    fn every_machine_folds_to_the_same_state(
        (ops, shuffled) in history().prop_flat_map(|ops| {
            let twice: Vec<LoopOp> = ops.iter().chain(&ops[..ops.len() / 2]).cloned().collect();
            (Just(ops), Just(twice).prop_shuffle())
        })
    ) {
        let expected = State::fold(&ops, time(60));
        prop_assert_eq!(&State::fold(&shuffled, time(60)), &expected);

        // The store keeps one operation for each slot.
        let mut kept: HashMap<String, LoopOp> = HashMap::new();
        for op in shuffled {
            let key = slot(&op).unwrap_or_else(|| op.request.to_string());
            if kept.get(&key).is_none_or(|old| order(old) < order(&op)) {
                kept.insert(key, op);
            }
        }
        prop_assert_eq!(State::fold(kept.values(), time(60)), expected);
    }

    /// The daemon applies its own operations one at a time, and folds them after a restart.
    #[test]
    fn applying_accepted_operations_equals_folding_them(mut ops in history()) {
        ops.sort_by(|a, b| order(a).cmp(&order(b)));
        let mut live = State::default();
        ops.retain(|op| {
            let before = live.clone();
            let accepted = live.apply(op).is_ok();
            if !accepted {
                assert_eq!(only(&live).info, only(&before).info);
                assert_eq!(only(&live).posts, only(&before).posts);
                live = before;
            }
            accepted
        });
        prop_assert_eq!(State::fold(&ops, time(60)), live);
    }

    #[test]
    fn a_loop_always_has_an_admin_and_lists_nobody_twice(ops in history()) {
        for end in 1..=ops.len() {
            let state = State::fold(&ops[..end], time(60));
            let members = &only(&state).info.members;
            prop_assert!(members.iter().any(|member| member.role == Role::Admin));
            let machines: HashSet<_> = members.iter().map(|member| member.machine).collect();
            prop_assert_eq!(machines.len(), members.len());
            let state = only(&state);
            // Whoever left takes along what they said about their threads.
            prop_assert!(state.claims(time(0)).all(|claim| machines.contains(&claim.machine)));
            prop_assert!(state.digests.keys().all(|key| machines.contains(&key.0)));
            prop_assert!(state.footprints.keys().all(|key| machines.contains(&key.0)));
            prop_assert!(state.presence.keys().all(|key| machines.contains(&key.0)));
        }
    }

    #[test]
    fn a_pair_of_threads_is_warned_once_for_each_file(ops in history()) {
        let state = State::fold(&ops, time(60));
        let found = warnings(only(&state), time(60));
        let mut pairs = HashSet::new();
        for warning in &found {
            prop_assert_ne!(warning.thread, warning.other);
            let (a, b) = (warning.thread, warning.other);
            prop_assert!(pairs.insert((a.min(b), a.max(b), warning.path.clone())));
        }
        prop_assert!(found.is_sorted_by(|a, b| (a.severity, a.at) >= (b.severity, b.at)));
    }

    #[test]
    fn checking_never_panics(first in any::<u32>(), last in any::<u32>(), text in ".{0,40}") {
        let _ = check(&print(1, &text, &[(first, last)], 0));
        let _ = check(&claim(ANA, 1, &text, 5));
        let _ = overlap(std::slice::from_ref(&text), &["src/**".into()]);
    }
}

fn glob() -> impl Strategy<Value = String> {
    let part = prop_oneof![
        4 => Just("a"), 4 => Just("b"), 6 => Just("/"), 2 => Just("*"), 2 => Just("**"),
        1 => Just("?"), 1 => Just("[ab]"), 1 => Just("[!a]"), 1 => Just("[!/]"),
        1 => Just("[a/]"), 1 => Just("{a,b}"), 1 => Just("{a/b,b}"), 1 => Just("{,a}"),
    ];
    vec(part, 1..7)
        .prop_map(|parts| parts.concat())
        .prop_filter("a valid claim", |glob| check_glob(glob).is_ok())
}

/// Every path of up to three names of one or two letters.
fn paths() -> &'static [String] {
    static PATHS: std::sync::LazyLock<Vec<String>> = std::sync::LazyLock::new(|| {
        let names = ["a", "b", "aa", "ab", "ba", "bb"].map(str::to_owned);
        let mut all = names.to_vec();
        let mut last = names.to_vec();
        for _ in 0..2 {
            last = last
                .iter()
                .flat_map(|path| names.iter().map(move |name| format!("{path}/{name}")))
                .collect();
            all.extend_from_slice(&last);
        }
        all
    });
    &PATHS
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 4096,
        max_global_rejects: 200_000,
        failure_persistence: None,
        ..Default::default()
    })]

    /// `overlap` may warn for nothing, but must never miss a file that both claims cover.
    #[test]
    fn overlap_is_never_missed(a in glob(), b in glob()) {
        let (a, b) = ([a], [b]);
        prop_assert_eq!(overlap(&a, &b), overlap(&b, &a));
        let (left, right) = (covers(&a), covers(&b));
        if let Some(path) = paths().iter().find(|p| left.is_match(p) && right.is_match(p)) {
            prop_assert!(overlap(&a, &b), "both cover {}", path);
        }
        for path in paths().iter().filter(|path| left.is_match(path)) {
            prop_assert!(may_cover(&starts(&a), path), "{} is covered", path);
        }
    }
}

/// What the daemon does before it sends a removal or a lower role.
fn with_seen(ops: &[LoopOp], mut action: LoopAction) -> LoopAction {
    let state = State::fold(ops, time(60));
    if let LoopAction::RemoveMember { machine, seen } = &mut action {
        *seen = Some(only(&state).changes_by(*machine));
    } else if let LoopAction::SetMember { member, seen } = &mut action {
        *seen = Some(only(&state).changes_by(member.machine));
    }
    action
}

/// What someone can send after they were removed: any change, with any date.
fn revenge() -> impl Strategy<Value = Vec<LoopOp>> {
    let change = prop_oneof![
        2 => (machine(), role()).prop_map(|(machine, role)| member(machine, "Mine", role)),
        2 => machine().prop_map(remove),
        2 => machine().prop_map(|machine| LoopAction::RemoveMember { machine, seen: Some(vec![]) }),
        1 => (machine(), role()).prop_map(|(machine, role)| {
            let LoopAction::SetMember { member, .. } = member(machine, "Mine", role) else {
                unreachable!()
            };
            LoopAction::SetMember { member, seen: Some(vec![]) }
        }),
        1 => Just(LoopAction::Edit { name: Some("Mine".into()), brief: None }),
    ];
    // Where Eva is not a member yet, she works together with Sam.
    let by = prop_oneof![3 => Just(SAM), 1 => Just(EVA)];
    vec((by, 0..60i64, change), 0..12).prop_map(|all| {
        let make = |(index, (by, at, action))| {
            let mut op = op(by, at, action);
            op.request = hl_core::RequestId::new(format!("late{index}"));
            op
        };
        all.into_iter().enumerate().map(make).collect()
    })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 2048, failure_persistence: None, ..Default::default() })]

    /// Someone who was removed or lowered cannot change the loop any more, whatever date they
    /// use and in whatever order it arrives. Eva is either a stranger, an admin after Sam, or
    /// an admin before Sam who removes Sam.
    #[test]
    fn nothing_sent_after_a_removal_changes_the_loop(
        late in revenge(), lower in any::<bool>(), known in any::<bool>(), eva in 0..3u8,
    ) {
        let mut ops = pair();
        let admins = match eva {
            0 => vec![(SAM, "Sam")],
            1 => vec![(SAM, "Sam"), (EVA, "Eva")],
            _ => vec![(EVA, "Eva"), (SAM, "Sam")],
        };
        for (at, (machine, name)) in (3..).zip(admins) {
            ops.push(op(ANA, at, member(machine, name, Role::Admin)));
        }
        if known {
            let edit = LoopAction::Edit { name: Some("Known".into()), brief: None };
            ops.push(op(SAM, 5, edit));
        }
        if eva > 0 {
            let edit = LoopAction::Edit { name: None, brief: Some("By Eva".into()) };
            ops.push(op(EVA, 6, edit));
        }
        let end = if lower { member(SAM, "Sam", Role::Viewer) } else { remove(SAM) };
        let by = if eva == 2 { EVA } else { ANA };
        ops.push(op(by, 30, with_seen(&ops, end)));
        let expected = State::fold(&ops, time(60));
        let info = &only(&expected).info;
        prop_assert_eq!(&info.name, if known { "Known" } else { "Sessions" });
        prop_assert_eq!(info.brief == "By Eva", eva > 0);

        // A lowered member may still leave later, which is their own decision.
        let leaves = |op: &LoopOp| op.at >= time(30) && matches!(
            op.action, LoopAction::RemoveMember { machine, .. } if machine == op.machine
        );
        ops.extend(late.into_iter().filter(|op| {
            (op.machine == SAM || eva == 0) && !(lower && leaves(op))
        }));
        ops.reverse();
        let state = State::fold(&ops, time(60));
        prop_assert_eq!(&only(&state).info, &only(&expected).info);
    }
}

#[test]
fn a_known_change_cannot_be_swapped_after_a_removal() {
    let mut ops = pair();
    ops.push(op(ANA, 3, member(SAM, "Sam", Role::Admin)));
    ops.push(op(SAM, 5, member(EVA, "Eva", Role::Viewer)));
    ops.push(op(ANA, 10, with_seen(&ops, remove(SAM))));
    assert_eq!(
        only(&State::fold(&ops, time(60))).role(EVA),
        Some(Role::Viewer)
    );
    // The same request and date, for a machine that has not seen the first one.
    ops[4] = op(SAM, 5, member(EVA, "Eva", Role::Admin));
    assert_eq!(only(&State::fold(&ops, time(60))).role(EVA), None);
}

#[test]
fn only_a_more_senior_admin_can_remove_an_admin() {
    let mut ops = pair();
    ops.push(op(ANA, 3, member(SAM, "Sam", Role::Admin)));
    ops.push(op(SAM, 4, member(EVA, "Eva", Role::Admin)));
    let mut state = State::fold(&ops, time(60));
    for (by, target) in [(SAM, ANA), (EVA, SAM)] {
        assert_eq!(
            state.apply(&op(by, 5, remove(target))),
            Err(Refused::Senior)
        );
        let lower = member(target, "Someone", Role::Editor);
        assert_eq!(state.apply(&op(by, 6, lower)), Err(Refused::Senior));
    }
    // Whoever leaves makes room for the next one.
    state.apply(&op(ANA, 7, remove(ANA))).unwrap();
    state.apply(&op(SAM, 8, remove(EVA))).unwrap();
}

#[test]
#[ignore = "measures time; run it with CARGO_PROFILE_DEV_OPT_LEVEL=3 and --nocapture"]
fn time_of_checking_a_large_loop() {
    use hl_core::{LoopAction::*, SessionId};
    let mut ops = pair();
    let mut at = 3;
    let mut push = |make: &dyn Fn(i64) -> LoopAction| {
        ops.push(op(ANA, at, make(at)));
        at += 1;
    };
    for n in 0..200u128 {
        push(&|_| claim(ANA, 1000 + n, &format!("src/area{n}/**"), 90_000));
    }
    for n in 0..2000u128 {
        push(&|at| {
            print(
                n % 40,
                &format!("src/area{}/f{}.rs", n % 200, n % 500),
                &[(1, 5)],
                at,
            )
        });
    }
    for n in 0..500u128 {
        push(&|at| reads(n % 40, &format!("src/area{}/f{}.rs", n % 200, n % 500), at));
    }
    let now = time(at + 1);
    let state = State::fold(&ops, now);
    let state = only(&state);
    let Footprint(mine) = print(99, "src/area7/f7.rs", &[(1, 5)], at) else {
        unreachable!()
    };
    assert_eq!(mine.thread, SessionId::from_u128(99));
    let time_it = |name: &str, f: &dyn Fn() -> usize| {
        let mut all: Vec<_> = (0..25)
            .map(|_| {
                let t = std::time::Instant::now();
                let n = f();
                (t.elapsed(), n)
            })
            .collect();
        all.sort();
        println!(
            "{name}: min {:?} median {:?} warnings {}",
            all[0].0, all[12].0, all[0].1
        );
    };
    time_it("before_write", &|| {
        crate::before_write(state, &mine, now).len()
    });
    time_it("warnings", &|| warnings(state, now).len());
}

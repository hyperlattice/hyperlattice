//! What must hold for any member list, whoever wrote the entries.

use super::*;
use crate::keys::public;
use proptest::collection::vec;
use proptest::prelude::*;

#[derive(Clone, Debug)]
enum Step {
    Invite {
        by: usize,
        role: Option<Role>,
        hours: i64,
    },
    Join {
        who: usize,
        with: usize,
    },
    SetRole {
        by: usize,
        whose: usize,
        role: Role,
    },
    Remove {
        by: usize,
        whose: usize,
    },
    RemoveMachine {
        by: usize,
        machine: usize,
    },
}

fn role() -> impl Strategy<Value = Role> {
    prop_oneof![
        Just(Role::Viewer),
        Just(Role::Participant),
        Just(Role::Editor),
        Just(Role::Admin)
    ]
}

fn step() -> impl Strategy<Value = Step> {
    let one = 0..5usize;
    prop_oneof![
        3 => (one.clone(), proptest::option::of(role()), -1..26i64)
            .prop_map(|(by, role, hours)| Step::Invite { by, role, hours }),
        4 => (one.clone(), 0..8usize).prop_map(|(who, with)| Step::Join { who, with }),
        2 => (one.clone(), one.clone(), role())
            .prop_map(|(by, whose, role)| Step::SetRole { by, whose, role }),
        1 => (one.clone(), one.clone()).prop_map(|(by, whose)| Step::Remove { by, whose }),
        1 => (one.clone(), one).prop_map(|(by, machine)| Step::RemoveMachine { by, machine }),
    ]
}

/// Everything a list says, in an order that does not depend on a hash.
fn members(roster: &Roster) -> String {
    let invitations = roster.invitations.iter().map(|known| format!("{known:?}"));
    let invitations: std::collections::BTreeSet<String> = invitations.collect();
    format!(
        "{:?} {:?} {:?} {invitations:?}",
        roster.people, roster.position, roster.at
    )
}

fn joiner(identity: &Identity, names: &NameKey) -> Joiner {
    Joiner {
        keys: identity.keys(),
        person: names.seal("Someone"),
        machine: names.seal("laptop"),
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, failure_persistence: None, ..Default::default() })]

    #[test]
    fn a_member_list_keeps_its_rules(steps in vec(step(), 0..30)) {
        let names = NameKey::generate();
        let machines: Vec<Identity> = (0..5).map(|_| Identity::generate()).collect();
        let first = Roster::create(&machines[0], &names, "Org", joiner(&machines[0], &names));
        let mut entries = vec![first.clone()];
        let mut roster = Roster::found(&first).unwrap();
        let mut invitations: Vec<SigningKey> = Vec::new();
        let mut used = Vec::new();

        for step in steps {
            let account = |index: usize| {
                let known = roster.find(machines[index].machine());
                known.map_or(AccountId::from_u128(1), |(account, ..)| account)
            };
            let was_admin = |index: usize| {
                let known = roster.find(machines[index].machine());
                known.is_some_and(|(_, person, _)| person.role == Role::Admin)
            };
            let (entry, needs_admin, by) = match step {
                Step::Invite { by, role, hours } => {
                    let key = SigningKey::from_bytes(&crate::keys::random());
                    let change = Change::Invite {
                        invitation: public(&key),
                        grant: role.map_or(Grant::Machine, Grant::Person),
                        expires_at: Utc::now() + chrono::Duration::hours(hours),
                    };
                    invitations.push(key);
                    (roster.draft(&machines[by], change), role.is_some(), by)
                }
                Step::Join { who, with } => {
                    let Some(key) = invitations.get(with) else { continue };
                    let entry =
                        roster.draft_join(&machines[who], key, joiner(&machines[who], &names));
                    if roster.clone().apply(&entry).is_ok() {
                        prop_assert!(!used.contains(&with), "an invitation worked twice");
                        used.push(with);
                    }
                    (entry, false, who)
                }
                Step::SetRole { by, whose, role } => {
                    let change = Change::SetRole { account: account(whose), role };
                    (roster.draft(&machines[by], change), true, by)
                }
                Step::Remove { by, whose } => {
                    let change = Change::Remove { account: account(whose) };
                    (roster.draft(&machines[by], change), true, by)
                }
                Step::RemoveMachine { by, machine } => {
                    let own = account(by) == account(machine);
                    let change = Change::RemoveMachine { machine: machines[machine].machine() };
                    (roster.draft(&machines[by], change), !own, by)
                }
            };
            let allowed = !needs_admin || was_admin(by);
            let before = members(&roster);
            // The entry of one list never fits another place in it.
            let mut later = roster.clone();
            match roster.apply(&entry) {
                Ok(()) => {
                    prop_assert!(allowed, "someone who is not an admin changed the list");
                    prop_assert_eq!(roster.clone().apply(&entry), Err(Invalid::NotNext));
                    entries.push(entry.clone());
                }
                Err(_) => prop_assert_eq!(members(&roster), before),
            }
            let mut forged = entry;
            forged.body = forged.body.replace("\"previous\"", " \"previous\"");
            prop_assert!(later.apply(&forged).is_err(), "a changed entry was accepted");

            let people = roster.people();
            prop_assert!(people.is_empty() || people.values().any(|p| p.role == Role::Admin));
            prop_assert!(people.values().all(|person| !person.machines.is_empty()));
            let owners = machines
                .iter()
                .map(|m| people.values().filter(|p| p.machines.contains_key(&m.machine())).count());
            prop_assert!(owners.into_iter().all(|count| count <= 1));
            if people.is_empty() {
                break;
            }
        }

        // Reading the list again, or in any two parts, gives the same members.
        let id = roster.id();
        let whole = Ledger::open(id, entries.clone()).unwrap();
        prop_assert_eq!(members(whole.roster()), members(&roster));
        for cut in 1..=entries.len() {
            let mut part = Ledger::open(id, entries[..cut].to_vec()).unwrap();
            let (from, rest) = whole.after(part.roster().position(), usize::MAX).unwrap();
            part.merge(from, rest).unwrap();
            // Sending everything once more changes nothing.
            part.merge(0, entries.clone()).unwrap();
            prop_assert_eq!(part.roster().position(), whole.roster().position());
        }
    }
}

/// An agent never gets more than the person it works for.
#[test]
fn an_agent_never_exceeds_its_person() {
    for role in [Role::Viewer, Role::Participant, Role::Editor, Role::Admin] {
        for own_claim in [false, true] {
            assert!(
                thread_role(role, true, own_claim) <= role,
                "{role:?} {own_claim}"
            );
            assert_eq!(thread_role(role, false, own_claim), role);
        }
    }
}

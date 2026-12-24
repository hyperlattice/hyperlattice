//! The member list: signed entries that only ever grow.
//!
//! Every member checks every entry itself, starting from the organization's ID, which is the
//! hash of the first entry. The hub applies the same rules, but nobody relies on that.

use crate::keys::{
    EntryHash, Identity, Keys, NameKey, OrganizationId, Sealed, SignKey, account, hash, sign,
    verify,
};
use chrono::{DateTime, Utc};
use ed25519_dalek::SigningKey;
use hl_core::{AccountId, MachineId, Role};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fmt;

pub const MAX_ENTRIES: u64 = 10_000;
const MAX_ENTRY_BYTES: usize = 4096;
const SIGNER: &[u8] = b"hyperlattice entry v1\0";
const INVITED: &[u8] = b"hyperlattice invited entry v1\0";

/// One signed change. The signatures cover the exact text of `body`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    body: String,
    signature: String,
    /// Made with the invitation's key, when a machine joins with one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    invitation: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    /// Ties the entry to its place, and to its organization. `None` for the first.
    previous: Option<EntryHash>,
    /// Never earlier than the entry before it.
    at: DateTime<Utc>,
    by: MachineId,
    change: Change,
}

// Unknown fields are refused so that an older version stops instead of skipping a rule.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    /// The first entry. The founder is the first admin.
    Create {
        name: Sealed,
        founder: Joiner,
    },
    Invite {
        invitation: SignKey,
        grant: Grant,
        expires_at: DateTime<Utc>,
    },
    Join {
        invitation: SignKey,
        joiner: Joiner,
    },
    SetRole {
        account: AccountId,
        role: Role,
    },
    /// Removes a person with all of their machines.
    Remove {
        account: AccountId,
    },
    /// Also how a machine leaves.
    RemoveMachine {
        machine: MachineId,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Joiner {
    pub keys: Keys,
    /// Not used if the machine joins a person who is already a member.
    pub person: Sealed,
    pub machine: Sealed,
}

/// What an invitation is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grant {
    /// A new person. Only admins can invite one.
    Person(Role),
    /// Another machine of the person who made the invitation.
    Machine,
}

/// Why an entry does not belong at the end of a list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invalid {
    Malformed,
    /// It does not follow the last entry.
    NotNext,
    Signature,
    NotAllowed,
    /// The invitation is unknown, used, expired, or no longer backed by an admin.
    Invitation,
    /// The person or machine it changes is not a member.
    NoSuchMember,
    LastAdmin,
    Full,
}

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Malformed => {
                "the member list has an entry this version cannot read; update Hyperlattice"
            }
            Self::NotNext => {
                "the hub's member list does not continue the one this machine has seen; it may \
                 have been restored from an old backup or tampered with"
            }
            Self::Signature => "the member list has an entry with a wrong signature",
            Self::NotAllowed => "only an admin can do that",
            Self::Invitation => {
                "the invitation was already used, has expired, or was withdrawn; ask for a new one"
            }
            Self::NoSuchMember => "that person or machine is not in the organization",
            Self::LastAdmin => "an organization needs an admin; make someone else an admin first",
            Self::Full => "the member list is full",
        })
    }
}

impl Entry {
    fn new(body: &Body, signer: &SigningKey, invitation: Option<&SigningKey>) -> Self {
        // The body has string keys and no custom serializers, so this cannot fail.
        let body = serde_json::to_string(body).unwrap_or_default();
        Self {
            signature: sign(signer, SIGNER, &body),
            invitation: invitation.map(|key| sign(key, INVITED, &body)),
            body,
        }
    }

    pub(crate) fn hash(&self) -> EntryHash {
        EntryHash(hash(
            b"hyperlattice entry hash v1\0",
            &[self.body.as_bytes()],
        ))
    }

    fn parse(&self) -> Result<Body, Invalid> {
        if self.body.len() > MAX_ENTRY_BYTES {
            return Err(Invalid::Malformed);
        }
        serde_json::from_str(&self.body).map_err(|_| Invalid::Malformed)
    }

    fn check(&self, key: &SignKey) -> Result<(), Invalid> {
        verify(key, SIGNER, &self.body, &self.signature)
            .then_some(())
            .ok_or(Invalid::Signature)
    }

    fn check_invitation(&self, key: &SignKey) -> Result<(), Invalid> {
        self.invitation
            .as_ref()
            .is_some_and(|signature| verify(key, INVITED, &self.body, signature))
            .then_some(())
            .ok_or(Invalid::Signature)
    }

    /// When the signer says it was made.
    pub(crate) fn at(&self) -> Result<DateTime<Utc>, Invalid> {
        self.parse().map(|body| body.at)
    }
}

#[derive(Clone, Debug)]
pub struct Person {
    pub name: Sealed,
    pub role: Role,
    pub machines: BTreeMap<MachineId, Machine>,
}

#[derive(Clone, Debug)]
pub struct Machine {
    pub name: Sealed,
    pub keys: Keys,
}

#[derive(Clone, Debug)]
struct Invitation {
    by: AccountId,
    grant: Grant,
    expires_at: DateTime<Utc>,
}

/// A place in a list. The hash covers everything up to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub len: u64,
    pub head: EntryHash,
}

/// Who is in the organization, after the entries applied so far.
#[derive(Clone, Debug)]
pub struct Roster {
    id: OrganizationId,
    name: Sealed,
    people: BTreeMap<AccountId, Person>,
    invitations: HashMap<SignKey, Invitation>,
    position: Position,
    at: DateTime<Utc>,
}

impl Roster {
    /// Starts an organization.
    pub(crate) fn create(
        identity: &Identity,
        names: &NameKey,
        name: &str,
        joiner: Joiner,
    ) -> Entry {
        Entry::new(
            &Body {
                previous: None,
                at: Utc::now(),
                by: identity.machine(),
                change: Change::Create {
                    name: names.seal(name),
                    founder: joiner,
                },
            },
            &identity.sign,
            None,
        )
    }

    /// Reads a list's first entry.
    pub(crate) fn found(entry: &Entry) -> Result<Self, Invalid> {
        let Body {
            previous: None,
            at,
            by,
            change: Change::Create { name, founder },
        } = entry.parse()?
        else {
            return Err(Invalid::NotNext);
        };
        entry.check(&founder.keys.sign)?;
        if by != founder.keys.machine() {
            return Err(Invalid::NotAllowed);
        }
        let head = entry.hash();
        let person = Person {
            name: founder.person,
            role: Role::Admin,
            machines: [(by, member(founder.machine, founder.keys))].into(),
        };
        Ok(Self {
            id: OrganizationId(head.0),
            name,
            people: [(account(&founder.keys.sign), person)].into(),
            invitations: HashMap::new(),
            position: Position { len: 1, head },
            at,
        })
    }

    /// Signs a change to follow this list.
    pub(crate) fn draft(&self, identity: &Identity, change: Change) -> Entry {
        Entry::new(&self.body(identity, change), &identity.sign, None)
    }

    /// Signs the entry with which a machine uses an invitation.
    pub(crate) fn draft_join(
        &self,
        identity: &Identity,
        invitation: &SigningKey,
        joiner: Joiner,
    ) -> Entry {
        let change = Change::Join {
            invitation: crate::keys::public(invitation),
            joiner,
        };
        let body = self.body(identity, change);
        Entry::new(&body, &identity.sign, Some(invitation))
    }

    fn body(&self, identity: &Identity, change: Change) -> Body {
        Body {
            previous: Some(self.position.head),
            // Another member's clock may be a little ahead.
            at: Utc::now().max(self.at),
            by: identity.machine(),
            change,
        }
    }

    /// Adds the next entry, or changes nothing if it breaks a rule.
    pub(crate) fn apply(&mut self, entry: &Entry) -> Result<(), Invalid> {
        let body = entry.parse()?;
        if body.previous != Some(self.position.head) || body.at < self.at {
            return Err(Invalid::NotNext);
        }
        if self.position.len >= MAX_ENTRIES {
            return Err(Invalid::Full);
        }
        let mut next = self.clone();
        next.at = body.at;
        next.invitations
            .retain(|_, invitation| invitation.expires_at >= body.at);
        next.change(entry, body.by, body.change)?;
        next.people.retain(|_, person| !person.machines.is_empty());
        let has_admin = next
            .people
            .values()
            .any(|person| person.role == Role::Admin);
        if !has_admin && !next.people.is_empty() {
            return Err(Invalid::LastAdmin);
        }
        next.invitations.retain(|_, i| {
            next.people
                .get(&i.by)
                .is_some_and(|p| matches!(i.grant, Grant::Machine) || p.role == Role::Admin)
        });
        next.position = Position {
            len: self.position.len + 1,
            head: entry.hash(),
        };
        *self = next;
        Ok(())
    }

    pub(crate) fn accepts_write(&self, key: SignKey, entry: &Entry) -> bool {
        let Ok(body) = entry.parse() else {
            return false;
        };
        match body.change {
            Change::Join { invitation, .. } => {
                invitation == key
                    && self
                        .invitations
                        .get(&key)
                        .is_some_and(|i| i.expires_at >= Utc::now())
            }
            _ => self.signer(&key) == Some(body.by),
        }
    }

    fn change(&mut self, entry: &Entry, by: MachineId, change: Change) -> Result<(), Invalid> {
        if let Change::Join { invitation, joiner } = change {
            return self.join(entry, by, invitation, joiner);
        }
        let (signer, person, machine) = self.find(by).ok_or(Invalid::NotAllowed)?;
        entry.check(&machine.keys.sign)?;
        let is_admin = person.role == Role::Admin;
        let admin = is_admin.then_some(()).ok_or(Invalid::NotAllowed);
        match change {
            Change::Create { .. } | Change::Join { .. } => return Err(Invalid::NotNext),
            Change::Invite {
                invitation,
                grant,
                expires_at,
            } => {
                if let Grant::Person(_) = grant {
                    admin?;
                }
                if expires_at <= self.at
                    || expires_at > self.at + chrono::Duration::hours(24)
                    || self.invitations.contains_key(&invitation)
                {
                    return Err(Invalid::Invitation);
                }
                let invited = Invitation {
                    by: signer,
                    grant,
                    expires_at,
                };
                self.invitations.insert(invitation, invited);
            }
            Change::SetRole { account, role } => {
                admin?;
                let person = self.people.get_mut(&account);
                person.ok_or(Invalid::NoSuchMember)?.role = role;
            }
            Change::Remove { account } => {
                admin?;
                let removed = self.people.remove(&account);
                removed.ok_or(Invalid::NoSuchMember)?;
            }
            Change::RemoveMachine { machine } => {
                let (owner, ..) = self.find(machine).ok_or(Invalid::NoSuchMember)?;
                if owner != signer {
                    admin?;
                }
                if let Some(person) = self.people.get_mut(&owner) {
                    person.machines.remove(&machine);
                }
            }
        }
        Ok(())
    }

    fn join(
        &mut self,
        entry: &Entry,
        by: MachineId,
        key: SignKey,
        joiner: Joiner,
    ) -> Result<(), Invalid> {
        // Taking it out is what makes it work only once.
        let invitation = self.invitations.remove(&key).ok_or(Invalid::Invitation)?;
        entry.check_invitation(&key)?;
        entry.check(&joiner.keys.sign)?;
        if by != joiner.keys.machine() || self.find(by).is_some() {
            return Err(Invalid::NotAllowed);
        }
        let machine = (by, member(joiner.machine, joiner.keys));
        let inviter = self
            .people
            .get_mut(&invitation.by)
            .ok_or(Invalid::Invitation)?;
        match invitation.grant {
            Grant::Machine => {
                inviter.machines.insert(machine.0, machine.1);
            }
            Grant::Person(role) => {
                let id = account(&key);
                if inviter.role != Role::Admin || self.people.contains_key(&id) {
                    return Err(Invalid::Invitation);
                }
                let person = Person {
                    name: joiner.person,
                    role,
                    machines: [machine].into(),
                };
                self.people.insert(id, person);
            }
        }
        Ok(())
    }

    pub fn id(&self) -> OrganizationId {
        self.id
    }

    pub fn name(&self) -> &Sealed {
        &self.name
    }

    pub fn people(&self) -> &BTreeMap<AccountId, Person> {
        &self.people
    }

    pub fn find(&self, machine: MachineId) -> Option<(AccountId, &Person, &Machine)> {
        self.people.iter().find_map(|(id, person)| {
            let machine = person.machines.get(&machine)?;
            Some((*id, person, machine))
        })
    }

    pub(crate) fn has(&self, machine: MachineId) -> bool {
        self.find(machine).is_some()
    }

    /// The machine that signs with this key.
    pub(crate) fn signer(&self, key: &SignKey) -> Option<MachineId> {
        self.people
            .values()
            .flat_map(|person| &person.machines)
            .find(|(_, machine)| machine.keys.sign == *key)
            .map(|(id, _)| *id)
    }

    pub(crate) fn is_invited(&self, key: &SignKey) -> bool {
        self.invitations.contains_key(key)
    }

    pub(crate) fn open_invitations(&self) -> usize {
        self.invitations.len()
    }

    pub(crate) fn machines(&self) -> usize {
        let machines = self.people.values().map(|person| person.machines.len());
        machines.sum()
    }

    pub fn position(&self) -> Position {
        self.position
    }
}

fn member(name: Sealed, keys: Keys) -> Machine {
    Machine { name, keys }
}

/// A verified list with all of its entries. It can only grow.
pub struct Ledger {
    entries: Vec<Entry>,
    roster: Roster,
}

impl Ledger {
    /// Checks a whole list against the organization's ID.
    pub fn open(id: OrganizationId, entries: Vec<Entry>) -> Result<Self, Invalid> {
        let (first, rest) = entries.split_first().ok_or(Invalid::NotNext)?;
        let mut roster = Roster::found(first)?;
        if roster.id != id {
            return Err(Invalid::NotNext);
        }
        for entry in rest {
            roster.apply(entry)?;
        }
        Ok(Self { entries, roster })
    }

    /// Takes in entries that start at `from`. Those already here must be the same.
    pub fn merge(&mut self, from: u64, entries: Vec<Entry>) -> Result<(), Invalid> {
        if from > self.roster.position.len {
            return Err(Invalid::NotNext);
        }
        for (position, entry) in (from..).zip(entries) {
            let known = usize::try_from(position)
                .ok()
                .and_then(|position| self.entries.get(position));
            match known {
                Some(known) if known.hash() == entry.hash() => {}
                Some(_) => return Err(Invalid::NotNext),
                None => {
                    self.roster.apply(&entry)?;
                    self.entries.push(entry);
                }
            }
        }
        Ok(())
    }

    /// The first `most` entries that someone at `position` has not seen, and where they
    /// start. Fails if their list is not the beginning of this one.
    pub(crate) fn after(
        &self,
        position: Position,
        most: usize,
    ) -> Result<(u64, Vec<Entry>), Invalid> {
        let len = self.roster.position.len;
        if position.len > len {
            // They are ahead, and will send what is missing here.
            return Ok((len, Vec::new()));
        }
        let start = usize::try_from(position.len).map_err(|_| Invalid::NotNext)?;
        let last = start.checked_sub(1).and_then(|last| self.entries.get(last));
        if last.map(Entry::hash) != Some(position.head) {
            return Err(Invalid::NotNext);
        }
        let entries = self.entries[start..].iter().take(most).cloned().collect();
        Ok((position.len, entries))
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn roster(&self) -> &Roster {
        &self.roster
    }
}

pub fn thread_role(role: Role, agent: bool, own_claim: bool) -> Role {
    let most = match (agent, own_claim) {
        (false, _) => Role::Admin,
        (true, true) => Role::Editor,
        (true, false) => Role::Participant,
    };
    role.min(most)
}

#[cfg(test)]
#[path = "roster_tests.rs"]
mod tests;

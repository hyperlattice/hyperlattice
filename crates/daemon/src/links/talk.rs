//! Messages between people, sent from daemon to daemon over their link.
//!
//! Every device keeps its own copy. A message waits in the outbox of each device it still has to
//! reach, so it arrives once that device is back. One person's devices also tell each other what
//! they sent, received and read, so a friend who is linked with one of them reaches all.

use super::{Answer, Ask, Link, dial, lock, put, short};
use crate::log::note;
use crate::protocol::{Access, Person, Talk, TalkMessage, TalkSummary, Talks as View};
use crate::server::{Home, Shared, create_private_folder};
use chrono::{DateTime, Utc};
use iroh::EndpointId;
use rusqlite::{Connection, OptionalExtension as _, Row, params};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use uuid::Uuid;

/// Fits into one message between devices, however its characters are written there.
const MAX_CHARACTERS: usize = 4000;
/// The newest unread messages, for notifications.
const FRESH: u32 = 20;
const MAX_PAGE: u32 = 5000;
/// The interface asks again after this.
const LONG_WAIT: Duration = Duration::from_secs(25);

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS people (id TEXT PRIMARY KEY, name TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS messages (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        id TEXT NOT NULL UNIQUE,
        person TEXT NOT NULL,
        mine INTEGER NOT NULL,
        text TEXT NOT NULL,
        at INTEGER NOT NULL,
        reply_to TEXT,
        read INTEGER NOT NULL,
        delivered INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS messages_of ON messages (person, seq);
    CREATE INDEX IF NOT EXISTS unread_of ON messages (person, seq) WHERE read = 0;
    CREATE INDEX IF NOT EXISTS replies_to ON messages (reply_to) WHERE reply_to IS NOT NULL;
    CREATE TABLE IF NOT EXISTS outbox (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        device TEXT NOT NULL,
        message TEXT NOT NULL,
        UNIQUE (device, message)
    );
    CREATE INDEX IF NOT EXISTS outbox_for ON outbox (device, seq);";

/// A message on its way to another device.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Letter {
    id: Uuid,
    text: String,
    /// Milliseconds, by the sender's clock.
    at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reply_to: Option<Uuid>,
    /// Only between one person's own devices, and ignored from anyone else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    copy: Option<Copy>,
}

/// What only this person's own devices may say about a message.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Copy {
    with: Person,
    mine: bool,
    read: bool,
    delivered: bool,
}

/// Who a letter came from.
enum Sender {
    Own,
    Friend(Person),
}

pub(crate) struct Talks {
    store: Mutex<Connection>,
    /// Changes with every message, and is another one after a restart.
    version: watch::Sender<u64>,
    /// Devices that a task is sending to now.
    sending: Mutex<HashSet<EndpointId>>,
}

type Stored<T> = rusqlite::Result<T>;

fn say(error: rusqlite::Error) -> String {
    format!("The messages could not be read or saved: {error}")
}

fn uuid(row: &Row<'_>, column: usize) -> Stored<Uuid> {
    let text: String = row.get(column)?;
    text.parse().map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

const COLUMNS: &str = "m.id, m.mine, m.text, m.at, m.reply_to, m.read, m.delivered";

fn message(row: &Row<'_>) -> Stored<TalkMessage> {
    Ok(TalkMessage {
        id: uuid(row, 0)?,
        mine: row.get(1)?,
        text: row.get(2)?,
        at: DateTime::from_timestamp_millis(row.get(3)?).unwrap_or_default(),
        reply_to: row
            .get::<_, Option<String>>(4)?
            .and_then(|id| id.parse().ok()),
        read: row.get(5)?,
        delivered: row.get(6)?,
    })
}

/// Starts a thread, or answers a message that isn't here. An answer to an answer counts as well.
const FIRST: &str = "NOT EXISTS (
    SELECT 1 FROM messages AS root
    WHERE root.id = m.reply_to AND root.person = m.person AND root.reply_to IS NULL
)";

fn list(
    store: &Connection,
    rest: &str,
    parameters: impl rusqlite::Params,
) -> Stored<Vec<TalkMessage>> {
    store
        .prepare_cached(&format!("SELECT {COLUMNS} FROM messages AS m {rest}"))?
        .query_map(parameters, message)?
        .collect()
}

fn queue(store: &Connection, id: Uuid, devices: &[EndpointId]) -> Stored<()> {
    if devices.is_empty() {
        return Ok(());
    }
    let id = id.to_string();
    let mut insert =
        store.prepare_cached("INSERT OR REPLACE INTO outbox (device, message) VALUES (?1, ?2)")?;
    for device in devices {
        insert.execute(params![device.to_string(), id])?;
    }
    Ok(())
}

fn meet(store: &Connection, person: &Person) -> Stored<()> {
    store
        .execute(
            "INSERT INTO people (id, name) VALUES (?1, ?2)
             ON CONFLICT (id) DO UPDATE SET name = excluded.name",
            params![person.id.to_string(), person.name],
        )
        .map(|_| ())
}

impl Talks {
    pub fn load(home: &Home) -> Result<Self, String> {
        create_private_folder(&home.folder()).map_err(|error| error.to_string())?;
        let file = home.folder().join("talks.db");
        let store = Connection::open(&file)
            .and_then(|store| {
                store.busy_timeout(Duration::from_secs(5))?;
                store.pragma_update(None, "secure_delete", "ON")?;
                store.execute_batch(SCHEMA)?;
                Ok(store)
            })
            .map_err(|error| format!("{}: {error}", file.display()))?;
        let start = u64::try_from(Utc::now().timestamp_millis()).unwrap_or_default();
        Ok(Self {
            store: Mutex::new(store),
            version: watch::Sender::new(start),
            sending: Mutex::default(),
        })
    }

    fn transaction<T>(&self, work: impl FnOnce(&Connection) -> Stored<T>) -> Result<T, String> {
        let mut store = lock(&self.store);
        let transaction = store.transaction().map_err(say)?;
        let result = work(&transaction).map_err(say)?;
        transaction.commit().map_err(say)?;
        Ok(result)
    }

    fn write<T>(&self, work: impl FnOnce(&Connection) -> Stored<T>) -> Result<T, String> {
        let result = self.transaction(work);
        self.version.send_modify(|version| *version += 1);
        result
    }

    /// Copies to our own devices and repeated receipts leave the conversation unchanged.
    fn receipt(&self, work: impl FnOnce(&Connection) -> Stored<bool>) -> Result<bool, String> {
        let changed = self.transaction(work)?;
        if changed {
            self.version.send_modify(|version| *version += 1);
        }
        Ok(changed)
    }

    fn read<T>(&self, work: impl FnOnce(&Connection) -> Stored<T>) -> Result<T, String> {
        work(&lock(&self.store)).map_err(say)
    }

    fn summaries(&self) -> Result<Vec<TalkSummary>, String> {
        self.read(|store| {
            // Seek to the last message for each person and count only the unread index entries.
            let mut latest = store.prepare_cached(&format!(
                "SELECT {COLUMNS}, p.id, p.name,
                        (SELECT COUNT(*) FROM messages WHERE person = p.id AND read = 0)
                 FROM people AS p JOIN messages AS m
                 ON m.seq = (SELECT MAX(seq) FROM messages WHERE person = p.id)
                 ORDER BY m.seq DESC"
            ))?;
            let mut fresh = store.prepare_cached(&format!(
                "SELECT {COLUMNS} FROM messages AS m
                 WHERE m.person = ?1 AND m.read = 0 ORDER BY m.seq DESC LIMIT ?2"
            ))?;
            latest
                .query_map([], |row| {
                    let person = Person {
                        id: uuid(row, 7)?,
                        name: row.get(8)?,
                    };
                    let unread = row.get(9)?;
                    let fresh = if unread == 0 {
                        Vec::new()
                    } else {
                        fresh
                            .query_map(params![person.id.to_string(), FRESH], message)?
                            .collect::<Stored<_>>()?
                    };
                    Ok(TalkSummary {
                        person,
                        connected: false,
                        last: Some(message(row)?),
                        unread,
                        fresh,
                    })
                })?
                .collect()
        })
    }

    fn known(&self, id: Uuid) -> Result<Option<Person>, String> {
        self.read(|store| {
            store
                .query_row(
                    "SELECT name FROM people WHERE id = ?1
                     AND EXISTS (SELECT 1 FROM messages WHERE person = ?1)",
                    [id.to_string()],
                    |row| {
                        Ok(Person {
                            id,
                            name: row.get(0)?,
                        })
                    },
                )
                .optional()
        })
    }

    /// The newest messages with all of their replies, or one message with its replies.
    fn page(&self, person: Uuid, thread: Option<Uuid>, limit: u32) -> Result<Talk, String> {
        let person = person.to_string();
        self.read(|store| {
            if let Some(thread) = thread {
                // Look up the thread by both indexes before filtering it to this person.
                let messages = list(
                    store,
                    "WHERE m.person = ?1 AND m.seq IN (
                        SELECT seq FROM messages WHERE id = ?2 OR reply_to = ?2
                     ) ORDER BY m.seq",
                    params![person, thread.to_string()],
                )?;
                return Ok(Talk {
                    messages,
                    more: false,
                });
            }
            let limit = limit.clamp(1, MAX_PAGE);
            let mut first = list(
                store,
                &format!("WHERE m.person = ?1 AND {FIRST} ORDER BY m.seq DESC LIMIT ?2"),
                params![person, limit + 1],
            )?;
            let more = first.len() > limit as usize;
            first.truncate(limit as usize);
            let mut replies = store.prepare_cached(&format!(
                "SELECT {COLUMNS} FROM messages AS m
                 WHERE m.reply_to = ?1 AND m.person = ?2 ORDER BY m.seq"
            ))?;
            let mut messages = Vec::with_capacity(first.len());
            for root in first.into_iter().rev() {
                let thread = root.reply_to.is_none().then_some(root.id);
                messages.push(root);
                if let Some(id) = thread {
                    for reply in replies.query_map(params![id.to_string(), person], message)? {
                        messages.push(reply?);
                    }
                }
            }
            Ok(Talk { messages, more })
        })
    }

    /// Keeps a message this user wrote. Sending the same one again changes nothing.
    fn write_down(
        &self,
        with: &Person,
        id: Uuid,
        text: &str,
        reply_to: Option<Uuid>,
        to: &[EndpointId],
    ) -> Result<(), String> {
        self.write(|store| {
            meet(store, with)?;
            // Threads have one level.
            let reply_to = match reply_to {
                Some(reply_to) => store
                    .query_row(
                        "SELECT COALESCE(reply_to, id) FROM messages WHERE id = ?1 AND person = ?2",
                        params![reply_to.to_string(), with.id.to_string()],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?,
                None => None,
            };
            let added = store.execute(
                "INSERT INTO messages (id, person, mine, text, at, reply_to, read, delivered)
                 VALUES (?1, ?2, 1, ?3, ?4, ?5, 1, 0) ON CONFLICT (id) DO NOTHING",
                params![
                    id.to_string(),
                    with.id.to_string(),
                    text,
                    Utc::now().timestamp_millis(),
                    reply_to,
                ],
            )?;
            if added > 0 {
                queue(store, id, to)
            } else {
                Ok(())
            }
        })
    }

    /// Keeps a message from another device. `pass_on` is this person's other devices, and
    /// `deliver` finds the devices of a friend. Replies with the devices that now have to hear.
    fn take(
        &self,
        from: Sender,
        letter: &Letter,
        pass_on: &[EndpointId],
        deliver: impl Fn(Uuid) -> Vec<EndpointId>,
    ) -> Result<Vec<EndpointId>, String> {
        let (with, mine, read, delivered) = match (from, &letter.copy) {
            (Sender::Friend(person), _) => (person, false, false, false),
            (Sender::Own, Some(copy)) => {
                let with = Person {
                    id: copy.with.id,
                    name: short(&copy.with.name),
                };
                (with, copy.mine, copy.read, copy.delivered)
            }
            (Sender::Own, None) => return Ok(Vec::new()),
        };
        // Refusing would only make it come again.
        if check(&letter.text).is_err() {
            return Ok(Vec::new());
        }
        let now = Utc::now().timestamp_millis();
        self.write(|store| {
            meet(store, &with)?;
            let (id, person) = (letter.id.to_string(), with.id.to_string());
            let added = store.execute(
                "INSERT INTO messages (id, person, mine, text, at, reply_to, read, delivered)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) ON CONFLICT (id) DO NOTHING",
                params![
                    id,
                    person,
                    mine,
                    letter.text,
                    // Their clock may be ahead.
                    letter.at.clamp(0, now),
                    letter.reply_to.map(|id| id.to_string()),
                    read || mine,
                    delivered,
                ],
            )?;
            let mut to = pass_on.to_vec();
            if added > 0 {
                if mine && !delivered {
                    to.extend(deliver(with.id));
                }
            } else {
                // Nobody changes a message, but this person's other devices may know more of it.
                let changed = store.execute(
                    "UPDATE messages SET read = read OR ?4, delivered = delivered OR ?5
                     WHERE id = ?1 AND person = ?2 AND mine = ?3
                       AND ((?4 AND NOT read) OR (?5 AND NOT delivered))",
                    params![id, person, mine, read, delivered],
                )?;
                if changed == 0 {
                    return Ok(Vec::new());
                }
            }
            queue(store, letter.id, &to)?;
            Ok(to)
        })
    }

    fn mark_read(&self, messages: &[Uuid], own: &[EndpointId]) -> Result<(), String> {
        self.receipt(|store| {
            let mut mark =
                store.prepare_cached("UPDATE messages SET read = 1 WHERE id = ?1 AND read = 0")?;
            let mut changed = false;
            for id in messages {
                if mark.execute([id.to_string()])? > 0 {
                    changed = true;
                    queue(store, *id, own)?;
                }
            }
            Ok(changed)
        })
        .map(|_| ())
    }

    /// The next letter for a device, and its place in the outbox.
    fn next(&self, device: EndpointId, own: bool) -> Result<Option<(i64, Letter)>, String> {
        self.read(|store| {
            store
                .prepare_cached(&format!(
                    "SELECT {COLUMNS}, p.id, p.name, o.seq FROM outbox AS o
                     JOIN messages AS m ON m.id = o.message
                     JOIN people AS p ON p.id = m.person
                     WHERE o.device = ?1 ORDER BY o.seq LIMIT 1"
                ))?
                .query_row([device.to_string()], |row| {
                    let message = message(row)?;
                    let with = Person {
                        id: uuid(row, 7)?,
                        name: row.get(8)?,
                    };
                    let letter = Letter {
                        id: message.id,
                        text: message.text,
                        at: message.at.timestamp_millis(),
                        reply_to: message.reply_to,
                        copy: own.then_some(Copy {
                            with,
                            mine: message.mine,
                            read: message.read,
                            delivered: message.delivered,
                        }),
                    };
                    Ok((row.get(9)?, letter))
                })
                .optional()
        })
    }

    /// A device has a message now. If its reader does, this person's own devices hear of it.
    fn arrived(&self, place: i64, id: Uuid, own: Option<&[EndpointId]>) -> Result<bool, String> {
        self.receipt(|store| {
            // A message that changed on the way has a new place.
            store.execute("DELETE FROM outbox WHERE seq = ?1", [place])?;
            let Some(own) = own else { return Ok(false) };
            let first = store.execute(
                "UPDATE messages SET delivered = 1 WHERE id = ?1 AND mine AND NOT delivered",
                [id.to_string()],
            )? > 0;
            if first {
                queue(store, id, own)?;
            }
            Ok(first)
        })
    }

    /// Copies everything to a device that has just become this person's.
    pub(super) fn copy_all(&self, device: EndpointId) -> Result<(), String> {
        self.write(|store| {
            store.execute(
                "INSERT OR REPLACE INTO outbox (device, message)
                 SELECT ?1, id FROM messages ORDER BY seq",
                [device.to_string()],
            )?;
            Ok(())
        })
    }

    /// Sends a friend's new device what never reached any of their devices.
    pub(super) fn try_again(&self, device: EndpointId, person: Uuid) -> Result<(), String> {
        self.write(|store| {
            store.execute(
                "INSERT OR REPLACE INTO outbox (device, message)
                 SELECT ?1, id FROM messages WHERE person = ?2 AND mine AND NOT delivered
                 ORDER BY seq",
                params![device.to_string(), person.to_string()],
            )?;
            Ok(())
        })
    }

    pub(super) fn drop_device(&self, device: EndpointId) -> Result<(), String> {
        self.write(|store| {
            store.execute("DELETE FROM outbox WHERE device = ?1", [device.to_string()])?;
            Ok(())
        })
    }

    /// Someone joined their devices, and is known by the other device's ID from now on.
    pub(super) fn rename(&self, before: Uuid, now: &Person) -> Result<(), String> {
        self.write(|store| {
            let (before, id) = (before.to_string(), now.id.to_string());
            if store.execute(
                "UPDATE messages SET person = ?2 WHERE person = ?1",
                [&before, &id],
            )? > 0
            {
                meet(store, now)?;
            }
            store.execute("DELETE FROM people WHERE id = ?1", [&before])?;
            Ok(())
        })
    }

    fn end(&self, person: Uuid) -> Result<(), String> {
        self.write(|store| {
            let person = person.to_string();
            store.execute(
                "DELETE FROM outbox WHERE message IN (SELECT id FROM messages WHERE person = ?1)",
                [&person],
            )?;
            store.execute("DELETE FROM messages WHERE person = ?1", [&person])?;
            store.execute("DELETE FROM people WHERE id = ?1", [&person])?;
            Ok(())
        })
    }
}

/// The text without space around it, if it can be sent.
fn check(text: &str) -> Result<&str, String> {
    let text = text.trim();
    if text.is_empty() {
        Err("Write something first.".into())
    } else if text.chars().count() > MAX_CHARACTERS {
        Err(format!(
            "A message can have up to {MAX_CHARACTERS} characters."
        ))
    } else {
        Ok(text)
    }
}

/// Anyone can claim to be this user. Only a device that may do everything here is theirs.
pub(super) fn is_own(shared: &Shared, link: &Link) -> bool {
    link.gives == Access::Owner && link.person.id == lock(&shared.links.saved).person
}

fn own_devices(shared: &Shared) -> Vec<EndpointId> {
    let links = shared.links.links();
    links
        .iter()
        .filter(|link| is_own(shared, link))
        .map(|link| link.id)
        .collect()
}

fn devices_of(shared: &Shared, person: Uuid) -> Vec<EndpointId> {
    let links = shared.links.links();
    links
        .iter()
        .filter(|link| link.person.id == person && !is_own(shared, link))
        .map(|link| link.id)
        .collect()
}

/// Every conversation. With the version that the client has, this waits until there is a newer one.
pub(crate) async fn talks(shared: &Shared, seen: Option<u64>) -> Result<View, String> {
    let mut version = shared.links.talks.version.subscribe();
    if seen.is_some_and(|seen| seen == *version.borrow_and_update()) {
        let _ = tokio::time::timeout(LONG_WAIT, version.changed()).await;
    }
    // Read first: a message that comes in between is then reported again, not missed.
    let version = *version.borrow_and_update();
    let links = shared.links.links();
    let any_own = links.iter().any(|link| is_own(shared, link));
    let mut talks = shared.links.talks.summaries()?;
    for talk in &mut talks {
        let link = links
            .iter()
            .find(|link| link.person.id == talk.person.id && !is_own(shared, link));
        if let Some(link) = link {
            talk.person.name.clone_from(&link.person.name);
        }
        talk.connected = link.is_some() || any_own;
    }
    Ok(View { version, talks })
}

pub(crate) fn talk(
    shared: &Shared,
    person: Uuid,
    thread: Option<Uuid>,
    limit: u32,
) -> Result<Talk, String> {
    shared.links.talks.page(person, thread, limit)
}

pub(crate) fn tell(
    shared: &Arc<Shared>,
    person: Uuid,
    id: Uuid,
    text: &str,
    reply_to: Option<Uuid>,
) -> Result<(), String> {
    let text = check(text)?;
    let talks = &shared.links.talks;
    let known = shared
        .links
        .links()
        .into_iter()
        .find(|link| link.person.id == person && !is_own(shared, link))
        .map(|link| link.person);
    let known = match known {
        Some(person) => Some(person),
        None => talks.known(person)?,
    };
    let mut to = devices_of(shared, person);
    to.extend(own_devices(shared));
    let known = known
        .filter(|_| !to.is_empty())
        .ok_or("You are not connected with them any more.")?;
    talks.write_down(&known, id, text, reply_to, &to)?;
    send(shared, to);
    Ok(())
}

pub(crate) fn heard(shared: &Arc<Shared>, messages: &[Uuid]) -> Result<(), String> {
    let own = own_devices(shared);
    shared.links.talks.mark_read(messages, &own)?;
    send(shared, own);
    Ok(())
}

pub(crate) fn end(shared: &Shared, person: Uuid) -> Result<(), String> {
    shared.links.talks.end(person)
}

/// A letter from a linked device.
pub(super) fn receive(
    shared: &Arc<Shared>,
    peer: EndpointId,
    letter: &Letter,
) -> Result<Answer, String> {
    let Some(link) = shared.links.link(peer) else {
        return Ok(Answer::Stranger);
    };
    let from = if is_own(shared, &link) {
        Sender::Own
    } else if shared.settings().paused {
        // It stays in their outbox until then.
        return Err("Sharing is paused there.".into());
    } else {
        Sender::Friend(link.person)
    };
    let mut others = own_devices(shared);
    others.retain(|id| *id != peer);
    let to = shared
        .links
        .talks
        .take(from, letter, &others, |person| devices_of(shared, person))?;
    send(shared, to);
    Ok(Answer::Done)
}

fn send(shared: &Arc<Shared>, devices: Vec<EndpointId>) {
    for device in devices {
        let shared = shared.clone();
        tokio::spawn(async move { deliver(&shared, device).await });
    }
}

/// Empties a device's outbox, in order. What can't be sent now stays for the next try.
pub(super) async fn deliver(shared: &Arc<Shared>, device: EndpointId) {
    let talks = &shared.links.talks;
    if !lock(&talks.sending).insert(device) {
        return;
    }
    while let Some(link) = shared.links.link(device) {
        let own = is_own(shared, &link);
        let (place, letter) = {
            // Whoever adds one now finds this task gone, and starts another.
            let mut sending = lock(&talks.sending);
            match talks.next(device, own) {
                Ok(Some(next)) => next,
                Ok(None) => {
                    sending.remove(&device);
                    return;
                }
                Err(error) => {
                    note(error);
                    break;
                }
            }
        };
        let id = letter.id;
        let answer = async { put(&dial(shared, device.into()).await?, &Ask::Tell(letter)).await };
        if !matches!(answer.await, Ok(Answer::Done)) {
            break;
        }
        let others = (!own).then(|| own_devices(shared));
        match talks.arrived(place, id, others.as_deref()) {
            Ok(true) => send(shared, others.unwrap_or_default()),
            Ok(false) => {}
            Err(error) => {
                note(error);
                break;
            }
        }
    }
    lock(&talks.sending).remove(&device);
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;

    struct Device {
        _dir: tempfile::TempDir,
        id: EndpointId,
        talks: Talks,
    }

    fn device() -> Device {
        let dir = tempfile::tempdir().unwrap();
        let home = Home {
            config: dir.path().join("config"),
            data: dir.path().join("data"),
        };
        Device {
            talks: Talks::load(&home).unwrap(),
            id: SecretKey::generate().public(),
            _dir: dir,
        }
    }

    fn person(name: &str) -> Person {
        Person {
            id: Uuid::new_v4(),
            name: name.into(),
        }
    }

    impl Device {
        fn write(&self, with: &Person, text: &str, reply: Option<Uuid>, to: &[&Device]) -> Uuid {
            let id = Uuid::new_v4();
            let to: Vec<_> = to.iter().map(|device| device.id).collect();
            self.talks.write_down(with, id, text, reply, &to).unwrap();
            id
        }

        /// Sends what waits here for a friend's device.
        fn send(&self, me: &Person, to: &Device, own: &[&Device]) {
            let own: Vec<_> = own.iter().map(|device| device.id).collect();
            while let Some((place, letter)) = self.talks.next(to.id, false).unwrap() {
                let from = Sender::Friend(me.clone());
                to.talks.take(from, &letter, &[], |_| vec![]).unwrap();
                self.talks.arrived(place, letter.id, Some(&own)).unwrap();
            }
        }

        /// Sends what waits here for another device of the same person.
        fn copy(&self, to: &Device, friends: &[EndpointId]) -> usize {
            let mut sent = 0;
            while let Some((place, letter)) = self.talks.next(to.id, true).unwrap() {
                to.talks
                    .take(Sender::Own, &letter, &[], |_| friends.to_vec())
                    .unwrap();
                self.talks.arrived(place, letter.id, None).unwrap();
                sent += 1;
            }
            sent
        }

        fn texts(&self, person: &Person) -> Vec<String> {
            self.all(person).into_iter().map(|m| m.text).collect()
        }

        fn all(&self, person: &Person) -> Vec<TalkMessage> {
            self.talks.page(person.id, None, 100).unwrap().messages
        }

        fn unread(&self) -> u32 {
            let talks = self.talks.summaries().unwrap();
            talks.iter().map(|talk| talk.unread).sum()
        }
    }

    #[test]
    fn a_message_waits_until_it_arrives_and_comes_once() {
        let (roy, sam) = (person("Roy"), person("Sam"));
        let (here, there) = (device(), device());
        let id = here.write(&sam, "hi", None, &[&there]);
        // Trying again, as after a lost answer, changes nothing.
        here.talks
            .write_down(&sam, id, "hi", None, &[there.id])
            .unwrap();
        here.write(&sam, "are you there?", None, &[&there]);
        assert!(here.all(&sam).iter().all(|m| m.mine && !m.delivered));
        here.send(&roy, &there, &[]);
        here.talks.write(|s| queue(s, id, &[there.id])).unwrap();
        here.send(&roy, &there, &[]);

        assert!(here.all(&sam).iter().all(|m| m.delivered));
        assert_eq!(there.texts(&roy), ["hi", "are you there?"]);
        assert!(there.all(&roy).iter().all(|m| !m.mine));
        assert_eq!((here.unread(), there.unread()), (0, 2));
        there.talks.mark_read(&[id], &[]).unwrap();
        assert_eq!(there.unread(), 1);
    }

    #[test]
    fn summaries_keep_the_latest_message_and_only_the_newest_unread_previews() {
        let (sam, ana) = (person("Sam"), person("Ana"));
        let here = device();
        let mut ids = Vec::new();
        for i in 0..FRESH + 2 {
            let letter = Letter {
                id: Uuid::new_v4(),
                text: i.to_string(),
                at: 0,
                reply_to: None,
                copy: None,
            };
            here.talks
                .take(Sender::Friend(sam.clone()), &letter, &[], |_| vec![])
                .unwrap();
            ids.push(letter.id);
        }
        let last = here.write(&ana, "hi", None, &[]);
        let newest = ids.pop().unwrap();
        here.talks.mark_read(&[newest], &[]).unwrap();

        let summaries = here.talks.summaries().unwrap();
        let [first, second] = summaries.as_slice() else {
            panic!("two conversations");
        };
        assert_eq!(first.person.id, ana.id);
        assert_eq!(first.last.as_ref().unwrap().id, last);
        assert_eq!(first.unread, 0);
        assert!(first.fresh.is_empty());
        assert_eq!(second.person.id, sam.id);
        assert_eq!(second.last.as_ref().unwrap().id, newest);
        assert_eq!(second.unread, FRESH + 1);
        assert!(
            second
                .fresh
                .iter()
                .map(|m| m.id)
                .eq(ids.into_iter().rev().take(FRESH as usize))
        );
    }

    #[test]
    fn copying_the_outbox_does_not_refresh_the_sender_until_delivery_changes() {
        let (here, other, friend) = (device(), device(), device());
        let sam = person("Sam");
        let first = here.write(&sam, "one", None, &[&friend]);
        here.write(&sam, "two", None, &[&friend]);
        here.talks.copy_all(other.id).unwrap();
        let changes = here.talks.version.subscribe();
        assert_eq!(here.copy(&other, &[]), 2);
        assert_eq!(other.texts(&sam), ["one", "two"]);
        assert!(!changes.has_changed().unwrap());

        let (place, letter) = here.talks.next(friend.id, false).unwrap().unwrap();
        assert_eq!(letter.id, first);
        assert!(here.talks.arrived(place, first, Some(&[other.id])).unwrap());
        assert!(changes.has_changed().unwrap());
        assert_eq!(here.copy(&other, &[]), 1);
        assert!(other.all(&sam)[0].delivered);
    }

    #[test]
    fn replies_stay_with_their_message() {
        let sam = person("Sam");
        let here = device();
        let first = here.write(&sam, "first", None, &[]);
        here.write(&sam, "second", None, &[]);
        let reply = here.write(&sam, "reply", Some(first), &[]);
        here.write(&sam, "reply to the reply", Some(reply), &[]);
        assert_eq!(
            here.texts(&sam),
            ["first", "reply", "reply to the reply", "second"]
        );
        let newest = here.talks.page(sam.id, None, 1).unwrap();
        assert_eq!((newest.messages.len(), newest.more), (1, true));
        let thread = here.talks.page(sam.id, Some(first), 1).unwrap().messages;
        assert_eq!(thread.len(), 3);
        assert!(thread[1..].iter().all(|m| m.reply_to == Some(first)));
        // A reply shows in the open if its message was deleted or never came.
        here.talks
            .write(|store| store.execute("DELETE FROM messages WHERE id = ?1", [first.to_string()]))
            .unwrap();
        assert_eq!(here.texts(&sam), ["second", "reply", "reply to the reply"]);
    }

    #[test]
    fn my_devices_share_what_i_sent_received_and_read() {
        let (roy, sam) = (person("Roy"), person("Sam"));
        let (desktop, laptop, friend) = (device(), device(), device());
        // Only the desktop is linked with the friend.
        laptop.write(&sam, "from the laptop", None, &[&desktop]);
        laptop.copy(&desktop, &[friend.id]);
        desktop.send(&roy, &friend, &[&laptop]);
        assert_eq!(friend.texts(&roy), ["from the laptop"]);
        assert!(!laptop.all(&sam)[0].delivered);
        assert_eq!(desktop.copy(&laptop, &[]), 1);
        assert!(laptop.all(&sam)[0].delivered);

        let answer = friend.write(&roy, "hello", None, &[&desktop]);
        let (_, letter) = friend.talks.next(desktop.id, false).unwrap().unwrap();
        let from = Sender::Friend(sam.clone());
        desktop
            .talks
            .take(from, &letter, &[laptop.id], |_| vec![])
            .unwrap();
        desktop.copy(&laptop, &[]);
        assert_eq!(laptop.unread(), 1);
        laptop.talks.mark_read(&[answer], &[desktop.id]).unwrap();
        laptop.copy(&desktop, &[]);
        assert_eq!(desktop.unread(), 0);

        let fresh = device();
        desktop.talks.copy_all(fresh.id).unwrap();
        assert_eq!(desktop.copy(&fresh, &[]), 2);
        assert_eq!(fresh.texts(&sam), desktop.texts(&sam));
        assert_eq!(fresh.unread(), 0);
    }

    #[test]
    fn waiting_messages_survive_linking_again() {
        let (roy, sam) = (person("Roy"), person("Sam"));
        let (here, old, new) = (device(), device(), device());
        here.write(&sam, "arrived", None, &[&old]);
        here.send(&roy, &old, &[]);
        here.write(&sam, "waiting", None, &[&old]);
        here.write(&person("Ana"), "for Ana", None, &[]);
        here.talks.drop_device(old.id).unwrap();
        here.talks.try_again(new.id, sam.id).unwrap();
        here.send(&roy, &new, &[]);
        assert_eq!(new.texts(&roy), ["waiting"]);
        assert!(here.all(&sam).iter().all(|m| m.delivered));
        assert!(old.talks.next(new.id, false).unwrap().is_none());
    }

    #[test]
    fn a_friend_can_only_add_to_their_own_conversation() {
        let (sam, eve) = (person("Sam"), person("Eve"));
        let here = device();
        let mine = here.write(&sam, "secret plan", None, &[]);
        let letter = |id, text: &str| Letter {
            id,
            text: text.into(),
            at: i64::MAX,
            reply_to: Some(mine),
            copy: Some(Copy {
                with: sam.clone(),
                mine: true,
                read: true,
                delivered: true,
            }),
        };
        let take = |letter: &Letter| {
            let from = Sender::Friend(eve.clone());
            here.talks.take(from, letter, &[], |_| vec![]).unwrap();
        };
        take(&letter(mine, "changed"));
        assert_eq!(here.texts(&sam), ["secret plan"]);
        assert!(!here.all(&sam)[0].delivered);
        assert!(here.talks.known(eve.id).unwrap().is_none());
        assert_eq!(here.talks.known(sam.id).unwrap().unwrap().name, sam.name);
        take(&letter(Uuid::new_v4(), "I am Sam"));
        take(&letter(Uuid::new_v4(), "  "));
        take(&letter(Uuid::new_v4(), &"x".repeat(MAX_CHARACTERS + 1)));
        assert_eq!(here.texts(&sam), ["secret plan"]);
        for (person, expected) in [(&sam, "secret plan"), (&eve, "I am Sam")] {
            let thread = here.talks.page(person.id, Some(mine), 1).unwrap();
            assert_eq!(thread.messages.len(), 1);
            assert_eq!(thread.messages[0].text, expected);
        }
        let [message] = &here.all(&eve)[..] else {
            panic!("one message");
        };
        assert!(!message.mine && !message.read && message.at <= Utc::now());
    }

    #[test]
    fn the_longest_message_fits_between_devices() {
        for text in ["\u{1}", "\"", "😀"] {
            let text = text.repeat(MAX_CHARACTERS);
            let letter = Letter {
                id: Uuid::new_v4(),
                text,
                at: i64::MAX,
                reply_to: Some(Uuid::new_v4()),
                copy: Some(Copy {
                    with: person(&"😀".repeat(60)),
                    mine: true,
                    read: true,
                    delivered: true,
                }),
            };
            let size = serde_json::to_vec(&Ask::Tell(letter)).unwrap().len();
            assert!(size <= super::super::MAX_MESSAGE.into(), "{size}");
        }
    }

    #[test]
    fn a_conversation_follows_a_person_and_can_be_deleted() {
        let (old, sam) = (person("Sam"), person("Sam Okafor"));
        let (here, there) = (device(), device());
        here.write(&old, "hi", None, &[&there]);
        here.talks.rename(old.id, &sam).unwrap();
        let talks = here.talks.summaries().unwrap();
        assert_eq!(talks.len(), 1);
        assert_eq!(talks[0].person.name, "Sam Okafor");
        here.talks.end(sam.id).unwrap();
        assert!(here.talks.summaries().unwrap().is_empty());
        assert!(here.talks.next(there.id, false).unwrap().is_none());
    }
}

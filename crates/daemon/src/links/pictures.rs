//! The pictures that people choose for themselves.
//!
//! A device's card only says which picture its person has and since when. Whoever doesn't have that
//! one yet asks for it, once. Versions from before pictures ignore that part of the card, and are
//! never asked. Everything that comes from elsewhere is checked like the user's own choice.

use super::{Answer, Ask, Link, Links, Saved, greet_again, lock, request};
use crate::log::note;
use crate::protocol::Access;
use crate::server::{Home, Shared, create_private_folder, write_private};
use base64::Engine as _;
use base64::prelude::{BASE64_STANDARD, BASE64_URL_SAFE_NO_PAD};
use chrono::Utc;
use iroh::EndpointId;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// As text it still fits into one message between devices.
const MAX_BYTES: usize = 16 * 1024;
/// A small file can hold a picture that takes gigabytes to show.
const MAX_SIDE: u32 = 512;
/// The length of a SHA-256 digest as text.
const DIGEST: usize = 43;

/// Which picture someone has. The latest choice counts, also between one person's devices.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(super) struct Mark {
    /// Milliseconds, by the clock of the device it was chosen on.
    at: i64,
    /// `None` once the picture was removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hash: Option<String>,
}

impl Mark {
    pub fn is_valid(&self) -> bool {
        self.hash.as_ref().is_none_or(|hash| {
            hash.len() == DIGEST
                && hash
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Whose {
    You,
    Other(Uuid),
}

struct Kept {
    mark: Mark,
    /// In Base64.
    picture: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    at: i64,
    picture: Option<String>,
}

pub(super) struct Pictures {
    folder: PathBuf,
    /// Locked before the links, never while they are.
    kept: Mutex<HashMap<Whose, Kept>>,
    /// What devices have told of and not sent yet.
    wanted: Mutex<HashMap<EndpointId, (Uuid, Mark)>>,
}

fn hash(bytes: &[u8]) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(bytes))
}

/// The type of a picture and its size, by what is in it. Only types that every window shows, and
/// only pictures that stand still.
fn measure(bytes: &[u8]) -> Option<(&'static str, u32, u32)> {
    let byte = |at: usize| bytes.get(at).copied().map(u32::from);
    let big = |at: usize| Some(byte(at)? << 8 | byte(at + 1)?);
    let little = |at: usize| Some(byte(at)? | byte(at + 1)? << 8);
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let moves = bytes.windows(4).any(|part| part == b"acTL");
        if bytes.get(12..16)? != b"IHDR" || moves {
            return None;
        }
        let long = |at: usize| Some(big(at)? << 16 | big(at + 2)?);
        return Some(("image/png", long(16)?, long(20)?));
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12)? == b"WEBP" {
        let (width, height) = match bytes.get(12..16)? {
            b"VP8 " if bytes.get(23..26)? == b"\x9d\x01\x2a" => {
                (little(26)? & 0x3fff, little(28)? & 0x3fff)
            }
            b"VP8L" if byte(20)? == 0x2f => {
                let sizes = little(21)? | little(23)? << 16;
                ((sizes & 0x3fff) + 1, (sizes >> 14 & 0x3fff) + 1)
            }
            b"VP8X" if byte(20)? & 2 == 0 => {
                let side = |at: usize| Some((little(at)? | byte(at + 2)? << 16) + 1);
                (side(24)?, side(27)?)
            }
            _ => return None,
        };
        return Some(("image/webp", width, height));
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        let mut at = 2;
        loop {
            if byte(at)? != 0xff {
                return None;
            }
            match byte(at + 1)? {
                0xff => at += 1,
                0xc4 | 0xc8 | 0xcc => at += 2 + big(at + 2)? as usize,
                0xc0..=0xcf => return Some(("image/jpeg", big(at + 7)?, big(at + 5)?)),
                0xd0..=0xda => return None,
                _ => at += 2 + big(at + 2)? as usize,
            }
        }
    }
    None
}

/// Reads a picture as it is sent, if it may be used.
fn check(picture: &str) -> Result<(Vec<u8>, &'static str), String> {
    if picture.len() > MAX_BYTES.div_ceil(3) * 4 {
        return Err("This picture is too large.".into());
    }
    let unusable = "This is not a picture that can be used here.";
    let bytes = BASE64_STANDARD.decode(picture).map_err(|_| unusable)?;
    if bytes.len() > MAX_BYTES {
        return Err("This picture is too large.".into());
    }
    let (kind, width, height) = measure(&bytes).ok_or(unusable)?;
    if !(1..=MAX_SIDE).contains(&width) || !(1..=MAX_SIDE).contains(&height) {
        return Err("This picture is too large.".into());
    }
    Ok((bytes, kind))
}

/// Whose picture a device may tell of. Anyone can claim to be this user, and only a device that may
/// do everything here is theirs.
fn whose(saved: &Saved, link: &Link) -> Option<Whose> {
    match (link.gives == Access::Owner, link.person.id == saved.person) {
        (true, true) => Some(Whose::You),
        (false, false) => Some(Whose::Other(link.person.id)),
        _ => None,
    }
}

fn read(file: &Path) -> Option<(Whose, Kept)> {
    let name = file.file_name()?.to_str()?.strip_suffix(".json")?;
    let whose = match name {
        "you" => Whose::You,
        id => Whose::Other(id.parse().ok()?),
    };
    let Stored { at, picture } = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    let hash = match &picture {
        Some(picture) => Some(hash(&check(picture).ok()?.0)),
        None => None,
    };
    let mark = Mark { at, hash };
    Some((whose, Kept { mark, picture }))
}

impl Pictures {
    /// A picture that can't be read is asked for again, or chosen again.
    pub fn load(home: &Home) -> Self {
        let folder = home.folder().join("pictures");
        let kept = std::fs::read_dir(&folder)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| read(&entry.path()))
            .collect();
        Self {
            folder,
            kept: Mutex::new(kept),
            wanted: Mutex::default(),
        }
    }

    pub fn yours(&self) -> Option<Mark> {
        let kept = lock(&self.kept);
        kept.get(&Whose::You).map(|kept| kept.mark.clone())
    }

    /// This user's picture, and everyone else's by their ID.
    pub fn view(&self) -> (Option<String>, BTreeMap<Uuid, String>) {
        let kept = lock(&self.kept);
        let hash = |whose: &Whose| kept.get(whose)?.mark.hash.clone();
        let others = kept.keys().filter_map(|whose| match whose {
            Whose::You => None,
            Whose::Other(id) => Some((*id, hash(whose)?)),
        });
        (hash(&Whose::You), others.collect())
    }

    /// A picture as an address that shows it.
    fn show(&self, hash: &str) -> Option<String> {
        let kept = lock(&self.kept);
        let picture = kept
            .values()
            .find(|kept| kept.mark.hash.as_deref() == Some(hash))?
            .picture
            .as_ref()?;
        let (_, kind) = check(picture).ok()?;
        Some(format!("data:{kind};base64,{picture}"))
    }

    fn file(&self, whose: Whose) -> PathBuf {
        self.folder.join(match whose {
            Whose::You => "you.json".to_owned(),
            Whose::Other(id) => format!("{id}.json"),
        })
    }

    fn keep(&self, all: &mut HashMap<Whose, Kept>, whose: Whose, kept: Kept) -> Result<(), String> {
        let file = self.file(whose);
        let text = serde_json::to_vec(&Stored {
            at: kept.mark.at,
            picture: kept.picture.clone(),
        })
        .unwrap_or_default();
        create_private_folder(&self.folder)
            .and_then(|()| write_private(&file, &text))
            .map_err(|error| format!("{}: {error}", file.display()))?;
        all.insert(whose, kept);
        Ok(())
    }

    /// Chooses this user's picture, or removes it. Replies with whether it is another one now.
    pub fn choose(&self, picture: Option<String>) -> Result<bool, String> {
        let hash = match &picture {
            Some(picture) => Some(hash(&check(picture)?.0)),
            None => None,
        };
        let mut all = lock(&self.kept);
        let before = all.get(&Whose::You).map(|kept| &kept.mark);
        if before.and_then(|mark| mark.hash.as_ref()) == hash.as_ref() {
            return Ok(false);
        }
        // Later than the one before, even if the clock was set back or another device's is ahead.
        let at = before.map_or(i64::MIN, |mark| mark.at.saturating_add(1));
        let mark = Mark {
            at: at.max(Utc::now().timestamp_millis()),
            hash,
        };
        self.keep(&mut all, Whose::You, Kept { mark, picture })?;
        Ok(true)
    }
}

impl Links {
    pub(crate) fn picture(&self, hash: &str) -> Option<String> {
        self.pictures.show(hash)
    }

    /// Drops the pictures of people who are no longer linked.
    pub(super) fn drop_pictures(&self) {
        let pictures = &self.pictures;
        let mut all = lock(&pictures.kept);
        let saved = lock(&self.saved);
        all.retain(|kept, _| {
            let stays = *kept == Whose::You
                || saved
                    .links
                    .iter()
                    .any(|link| whose(&saved, link) == Some(*kept));
            if !stays && let Err(error) = std::fs::remove_file(pictures.file(*kept)) {
                note(format!("a picture was not removed: {error}"));
            }
            stays
        });
        lock(&pictures.wanted).retain(|id, (person, _)| {
            saved
                .links
                .iter()
                .any(|link| link.id == *id && link.person.id == *person)
        });
    }

    /// Takes in what a device's card says. Replies with whether this user's picture changed.
    fn hear_of_picture(&self, peer: EndpointId, person: Uuid, mark: Mark) -> Result<bool, String> {
        let pictures = &self.pictures;
        let mut all = lock(&pictures.kept);
        // Whoever unlinks this device now removes its picture after this.
        let Some(whose) = self.whose(peer, person) else {
            return Ok(false);
        };
        let held = all.get(&whose);
        if held.is_some_and(|held| held.mark >= mark) {
            lock(&pictures.wanted).remove(&peer);
            return Ok(false);
        }
        let picture = match (&mark.hash, held) {
            (None, _) => None,
            (hash, Some(held)) if held.mark.hash == *hash => held.picture.clone(),
            _ => {
                lock(&pictures.wanted).insert(peer, (person, mark));
                return Ok(false);
            }
        };
        lock(&pictures.wanted).remove(&peer);
        pictures.keep(&mut all, whose, Kept { mark, picture })?;
        Ok(whose == Whose::You)
    }

    /// Keeps the picture that a device had told of. Replies with whether this user's changed.
    fn take_picture(
        &self,
        peer: EndpointId,
        person: Uuid,
        mark: Mark,
        picture: String,
    ) -> Result<bool, String> {
        let (bytes, _) = check(&picture)?;
        if mark.hash != Some(hash(&bytes)) {
            return Err("This is another picture than the one asked for.".into());
        }
        let pictures = &self.pictures;
        let mut all = lock(&pictures.kept);
        let Some(whose) = self.whose(peer, person) else {
            return Ok(false);
        };
        if all.get(&whose).is_some_and(|held| held.mark >= mark) {
            return Ok(false);
        }
        let picture = Some(picture);
        pictures.keep(&mut all, whose, Kept { mark, picture })?;
        Ok(whose == Whose::You)
    }

    // A device can join a different person while a request is in flight.
    fn whose(&self, peer: EndpointId, person: Uuid) -> Option<Whose> {
        let saved = lock(&self.saved);
        let link = saved
            .links
            .iter()
            .find(|link| link.id == peer && link.person.id == person)?;
        whose(&saved, link)
    }

    /// Hands out this user's picture. Everyone else's comes from themselves.
    pub(super) fn lend_picture(&self, peer: EndpointId, hash: &str) -> Answer {
        if self.link(peer).is_none() {
            return Answer::Stranger;
        }
        lock(&self.pictures.kept)
            .get(&Whose::You)
            .filter(|kept| kept.mark.hash.as_deref() == Some(hash))
            .and_then(|kept| kept.picture.clone())
            // It has changed since, which the next card says.
            .map_or(Answer::Done, |picture| Answer::Picture { picture })
    }
}

/// Tells every device that is online. The others hear of it when they come back.
fn announce(shared: &Arc<Shared>) {
    for link in shared.links.links() {
        if shared.links.live(link.id).is_some() {
            let shared = shared.clone();
            tokio::spawn(async move { greet_again(&shared, link.id).await });
        }
    }
}

pub(crate) fn choose(shared: &Arc<Shared>, picture: Option<String>) -> Result<(), String> {
    if shared.links.pictures.choose(picture)? {
        announce(shared);
    }
    Ok(())
}

/// Takes in what a card says, and gets the picture if it is a new one.
pub(super) fn hear(shared: &Arc<Shared>, peer: EndpointId, person: Uuid, mark: Option<Mark>) {
    let Some(mark) = mark else { return };
    match shared.links.hear_of_picture(peer, person, mark) {
        Ok(true) => announce(shared),
        Ok(false) => fetch(shared, peer),
        Err(error) => note(error),
    }
}

/// Gets the picture that a device told of. What can't be sent now is left for the next try.
pub(super) fn fetch(shared: &Arc<Shared>, peer: EndpointId) {
    let Some((person, mark)) = lock(&shared.links.pictures.wanted).remove(&peer) else {
        return;
    };
    let shared = shared.clone();
    tokio::spawn(async move {
        let hash = mark.hash.clone().unwrap_or_default();
        match request(&shared, peer, &Ask::Picture { hash }).await {
            Ok(Answer::Picture { picture }) => {
                match shared.links.take_picture(peer, person, mark, picture) {
                    Ok(true) => announce(&shared),
                    Ok(false) => {}
                    Err(error) => note(format!("a picture was ignored: {error}")),
                }
            }
            Err(_) if shared.links.whose(peer, person).is_some() => {
                lock(&shared.links.pictures.wanted)
                    .entry(peer)
                    .or_insert((person, mark));
            }
            Ok(_) | Err(_) => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Device, device, home};
    use super::super::{Card, MAX_MESSAGE, introduce, tidy};
    use super::*;
    use crate::protocol::Person;
    use serde_json::{Value, json};

    /// A WebP picture, as far as this checks one.
    fn webp(side: u16, seed: u8, length: usize) -> Vec<u8> {
        let mut bytes = b"RIFF\0\0\0\0WEBPVP8 \0\0\0\0\0\0\0\x9d\x01\x2a".to_vec();
        bytes.extend(side.to_le_bytes());
        bytes.extend(side.to_le_bytes());
        bytes.resize(length.max(bytes.len()), seed);
        bytes
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        bytes.extend(width.to_be_bytes());
        bytes.extend(height.to_be_bytes());
        bytes
    }

    fn jpeg(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = vec![0xff, 0xd8, 0xff, 0xe0, 0, 4, 0, 0, 0xff, 0xc0, 0, 11, 8];
        bytes.extend(height.to_be_bytes());
        bytes.extend(width.to_be_bytes());
        bytes
    }

    fn text(bytes: &[u8]) -> String {
        BASE64_STANDARD.encode(bytes)
    }

    fn picture(seed: u8) -> String {
        text(&webp(128, seed, 200))
    }

    impl Device {
        fn picture_of(&self, peer: EndpointId) -> Option<String> {
            let (you, others) = self.links.pictures.view();
            match self.links.whose(peer, self.links.link(peer)?.person.id)? {
                Whose::You => you,
                Whose::Other(id) => others.get(&id).cloned(),
            }
        }

        fn yours(&self) -> Option<String> {
            self.links.pictures.view().0
        }

        /// What happens when `from`, linked here as `peer`, sends its card. Its own link with this
        /// device is `back`.
        fn meet(&self, peer: EndpointId, from: &Device, back: EndpointId) -> bool {
            let Some(mark) = from.links.pictures.yours() else {
                return false;
            };
            let person = self.links.link(peer).unwrap().person.id;
            if self.links.hear_of_picture(peer, person, mark).unwrap() {
                return true;
            }
            let Some((person, mark)) = lock(&self.links.pictures.wanted).remove(&peer) else {
                return false;
            };
            let hash = mark.hash.clone().unwrap();
            match from.links.lend_picture(back, &hash) {
                Answer::Picture { picture } => self
                    .links
                    .take_picture(peer, person, mark, picture)
                    .unwrap(),
                _ => panic!("no picture"),
            }
        }
    }

    #[test]
    fn only_small_pictures_of_known_types_are_taken() {
        for (bytes, kind) in [
            (webp(128, 1, MAX_BYTES), "image/webp"),
            (png(MAX_SIDE, 1), "image/png"),
            (jpeg(128, 128), "image/jpeg"),
        ] {
            assert_eq!(check(&text(&bytes)).unwrap().1, kind);
        }
        let moving = [png(128, 128), b"acTL".to_vec()].concat();
        let mut animated = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\x02\0\0\0".to_vec();
        animated.extend([127, 0, 0, 127, 0, 0]);
        for bytes in [
            b"<svg xmlns='http://www.w3.org/2000/svg'/>".to_vec(),
            b"GIF89a\x01\0\x01\0".to_vec(),
            Vec::new(),
            b"\x89PNG\r\n\x1a\n".to_vec(),
            vec![0xff, 0xd8, 0xff, 0xff],
            vec![0xff, 0xd8, 0xff, 0xe0, 0, 0],
            moving,
            animated,
            webp(128, 1, MAX_BYTES + 1),
            webp(0, 1, 100),
            png(MAX_SIDE + 1, 1),
            png(60_000, 60_000),
            jpeg(128, 9000),
        ] {
            assert!(check(&text(&bytes)).is_err(), "{:?}", bytes.get(..30));
        }
        assert!(check("not Base64").is_err());
        assert!(check(&"A".repeat(1 << 20)).is_err());
    }

    #[test]
    fn a_picture_survives_a_restart_and_a_broken_file_is_no_picture() {
        let device = device();
        assert!(device.links.pictures.choose(Some(picture(1))).unwrap());
        assert!(!device.links.pictures.choose(Some(picture(1))).unwrap());
        let hash = device.yours().unwrap();
        let device = device.restart();
        assert_eq!(device.yours().unwrap(), hash);
        let shown = device.links.pictures.show(&hash).unwrap();
        assert_eq!(shown, format!("data:image/webp;base64,{}", picture(1)));
        assert!(device.links.pictures.show("another").is_none());

        // A bad choice changes nothing.
        assert!(device.links.pictures.choose(Some(text(b"GIF89a"))).is_err());
        assert_eq!(device.yours().unwrap(), hash);
        let file = home(&device.dir).folder().join("pictures/you.json");
        std::fs::write(&file, r#"{"at":1,"picture":"PHN2Zy8+"}"#).unwrap();
        assert!(device.restart().yours().is_none());
    }

    #[test]
    fn a_change_and_a_removal_reach_a_friend_and_unlinking_forgets_it() {
        let (here, sam) = (device(), device());
        let peer = here.link(Access::Guest, &[]);
        let back = sam.link(Access::Guest, &[]);
        assert!(!here.meet(peer, &sam, back));
        for seed in [1, 2] {
            sam.links.pictures.choose(Some(picture(seed))).unwrap();
            assert!(!here.meet(peer, &sam, back));
            assert_eq!(here.picture_of(peer), sam.yours());
        }
        // An older card, from a device that was away, doesn't bring back an older one.
        let old = Mark {
            at: 1,
            hash: Some(hash(b"old")),
        };
        let person = here.links.link(peer).unwrap().person.id;
        here.links.hear_of_picture(peer, person, old).unwrap();
        assert!(lock(&here.links.pictures.wanted).is_empty());
        sam.links.pictures.choose(None).unwrap();
        here.meet(peer, &sam, back);
        assert_eq!(here.picture_of(peer), None);

        sam.links.pictures.choose(Some(picture(3))).unwrap();
        here.meet(peer, &sam, back);
        let folder = home(&here.dir).folder().join("pictures");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        here.links
            .change(|saved| saved.links.retain(|link| link.id != peer))
            .unwrap();
        here.links.drop_pictures();
        assert!(here.links.pictures.view().1.is_empty());
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
        // What was still on its way comes too late.
        let mark = sam.links.pictures.yours().unwrap();
        assert!(
            !here
                .links
                .take_picture(peer, person, mark, picture(3))
                .unwrap()
        );
    }

    #[test]
    fn a_late_card_or_picture_does_not_follow_a_device_to_another_person() {
        let here = device();
        let peer = here.link(Access::Guest, &[]);
        let person = here.links.link(peer).unwrap().person.id;
        let mark = Mark {
            at: 1,
            hash: Some(hash(&webp(128, 1, 200))),
        };
        here.links
            .hear_of_picture(peer, person, mark.clone())
            .unwrap();
        here.links
            .change(|saved| saved.links[0].person.id = Uuid::new_v4())
            .unwrap();
        here.links.drop_pictures();
        here.links
            .hear_of_picture(peer, person, mark.clone())
            .unwrap();
        assert!(lock(&here.links.pictures.wanted).is_empty());
        here.links
            .take_picture(peer, person, mark, picture(1))
            .unwrap();
        assert!(here.links.pictures.view().1.is_empty());
        assert!(here.links.pictures.view().1.is_empty());
    }

    #[test]
    fn a_guest_sets_nobody_elses_picture() {
        let (here, sam, eve) = (device(), device(), device());
        here.links.pictures.choose(Some(picture(1))).unwrap();
        let peer = here.link(Access::Guest, &[]);
        let mallory = here.link(Access::Guest, &[]);
        let here = here.restart();
        sam.links.pictures.choose(Some(picture(2))).unwrap();
        here.meet(peer, &sam, sam.link(Access::Guest, &[]));
        let (yours, sams) = (here.yours(), here.picture_of(peer));
        eve.links.pictures.choose(Some(picture(3))).unwrap();
        let back = eve.link(Access::Guest, &[]);

        let person_of = |id| here.links.link(id).unwrap().person;
        let me = Person {
            id: lock(&here.links.saved).person,
            name: "Me".into(),
        };
        for claimed in [me.clone(), person_of(peer)] {
            let card = Card {
                person: claimed,
                name: "Laptop".into(),
                picture: None,
            };
            here.links
                .change(|saved| introduce(saved, mallory, card, Access::Guest))
                .unwrap();
            here.meet(mallory, &eve, back);
            assert_eq!(
                (here.yours(), here.picture_of(peer)),
                (yours.clone(), sams.clone())
            );
            assert_eq!(here.picture_of(mallory), eve.yours());
        }
        // Not even if an earlier version let it have this user's ID.
        here.links
            .change(|saved| {
                for link in &mut saved.links {
                    if link.id == mallory {
                        link.person.clone_from(&me);
                    }
                }
            })
            .unwrap();
        here.meet(mallory, &eve, back);
        assert_eq!(here.yours(), yours);
        // A stranger learns nothing.
        let stranger = iroh::SecretKey::generate().public();
        let answer = here.links.lend_picture(stranger, &yours.unwrap());
        assert!(matches!(answer, Answer::Stranger));
    }

    #[test]
    fn a_bad_picture_is_ignored_and_the_link_stays() {
        let here = device();
        let peer = here.link(Access::Guest, &[]);
        let person = here.links.link(peer).unwrap().person.id;
        let mark = |bytes: &[u8]| Mark {
            at: 5,
            hash: Some(hash(bytes)),
        };
        let svg = b"<svg/>";
        let large = webp(128, 1, MAX_BYTES + 1);
        for bytes in [svg.as_slice(), &large] {
            let taken = here
                .links
                .take_picture(peer, person, mark(bytes), text(bytes));
            assert!(taken.is_err());
        }
        let other = here
            .links
            .take_picture(peer, person, mark(b"other"), picture(1));
        assert!(other.is_err());
        assert_eq!(here.picture_of(peer), None);
        assert!(here.links.link(peer).is_some());
    }

    #[test]
    fn ones_own_devices_agree_on_the_latest() {
        let (desktop, laptop) = (device(), device());
        let id = lock(&desktop.links.saved).person;
        laptop.links.change(|saved| saved.person = id).unwrap();
        let there = desktop.link(Access::Owner, &[]);
        let back = laptop.link(Access::Owner, &[]);
        for (device, peer) in [(&desktop, there), (&laptop, back)] {
            device
                .links
                .change(|saved| {
                    for link in &mut saved.links {
                        if link.id == peer {
                            link.person.id = id;
                        }
                    }
                })
                .unwrap();
        }
        let sync = || {
            let changed = [
                desktop.meet(there, &laptop, back),
                laptop.meet(back, &desktop, there),
            ];
            assert_eq!(
                desktop.links.pictures.yours(),
                laptop.links.pictures.yours()
            );
            changed
        };
        desktop.links.pictures.choose(Some(picture(1))).unwrap();
        // Tells its friends about it too, and nobody is told twice.
        assert_eq!(sync(), [false, true]);
        assert_eq!(sync(), [false, false]);
        laptop.links.pictures.choose(Some(picture(2))).unwrap();
        assert_eq!(sync(), [true, false]);
        desktop.links.pictures.choose(None).unwrap();
        assert_eq!(sync(), [false, true]);
        assert_eq!(laptop.yours(), None);
        // Two choices at the same moment end the same way on both.
        for (device, seed) in [(&desktop, 3), (&laptop, 4)] {
            let bytes = webp(128, seed, 200);
            let mark = Mark {
                at: i64::MAX - 1,
                hash: Some(hash(&bytes)),
            };
            let kept = Kept {
                mark,
                picture: Some(text(&bytes)),
            };
            let mut all = lock(&device.links.pictures.kept);
            device
                .links
                .pictures
                .keep(&mut all, Whose::You, kept)
                .unwrap();
        }
        sync();
        assert!(desktop.yours().is_some());
        // A clock that is far ahead doesn't stop the next choice.
        desktop.links.pictures.choose(None).unwrap();
        sync();
        assert_eq!(laptop.yours(), None);
    }

    #[test]
    fn versions_without_pictures_still_understand_each_other() {
        /// The messages as they were before.
        #[derive(Deserialize, Serialize)]
        struct OldCard {
            person: Person,
            name: String,
        }
        #[derive(Deserialize)]
        #[serde(tag = "ask", rename_all = "snake_case")]
        enum OldAsk {
            Greet { from: OldCard, gives: Access },
        }
        let person = Person {
            id: Uuid::new_v4(),
            name: "Sam".into(),
        };
        let picture = Some(Mark {
            at: 7,
            hash: Some(hash(b"")),
        });
        let card = Card {
            person: person.clone(),
            name: "Laptop".into(),
            picture: picture.clone(),
        };
        let gives = Access::Guest;
        let new = serde_json::to_string(&Ask::Greet { from: card, gives }).unwrap();
        let OldAsk::Greet { from, gives } = serde_json::from_str(&new).unwrap();
        assert_eq!((from.person.id, gives), (person.id, Access::Guest));

        let old = json!({"ask": "greet", "gives": "guest", "from": from});
        let Ask::Greet { from, .. } = serde_json::from_value(old).unwrap() else {
            panic!("another message");
        };
        assert!(from.picture.is_none());
        let Ask::Greet { from, .. } = serde_json::from_str(&new).unwrap() else {
            panic!("another message");
        };
        assert_eq!(tidy(from.clone()).picture, picture);
        // Whoever has no picture sends the same card as before.
        let none = Card {
            picture: None,
            ..from
        };
        let sent: Value = serde_json::to_value(none).unwrap();
        assert!(sent.get("picture").is_none());
    }

    #[test]
    fn a_strange_mark_is_left_out() {
        for hash in ["", "../../you", &"é".repeat(DIGEST), &"x".repeat(9000)] {
            let card = Card {
                person: Person {
                    id: Uuid::new_v4(),
                    name: "Sam".into(),
                },
                name: "Laptop".into(),
                picture: Some(Mark {
                    at: 1,
                    hash: Some(hash.to_owned()),
                }),
            };
            assert!(tidy(card).picture.is_none(), "{hash:?}");
        }
    }

    #[test]
    fn the_largest_card_and_picture_fit_into_a_message() {
        let name = "😀".repeat(60);
        let card = Card {
            person: Person {
                id: Uuid::new_v4(),
                name: name.clone(),
            },
            name,
            picture: Some(Mark {
                at: i64::MIN,
                hash: Some(hash(b"")),
            }),
        };
        let greeting = Ask::Greet {
            from: card,
            gives: Access::Guest,
        };
        let picture = Answer::Picture {
            picture: text(&webp(128, 1, MAX_BYTES)),
        };
        for size in [
            serde_json::to_vec(&greeting).unwrap().len(),
            serde_json::to_vec(&picture).unwrap().len(),
        ] {
            assert!(size < MAX_MESSAGE.into(), "{size}");
        }
    }
}

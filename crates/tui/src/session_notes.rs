use crate::prefs::Prefs;
use eyre::Result;
use hl_core::SessionId;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub fn normalize_note(raw: &str) -> Option<String> {
    let normalized = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    (!normalized.is_empty()).then_some(normalized)
}

fn prefs_path(data: &Path) -> PathBuf {
    data.join("prefs.toml")
}

pub fn load(data: &Path) -> BTreeMap<SessionId, String> {
    Prefs::load(&prefs_path(data))
        .session_notes
        .into_iter()
        .filter_map(|(session, note)| normalize_note(&note).map(|note| (session, note)))
        .collect()
}

fn save(data: &Path, notes: &BTreeMap<SessionId, String>) -> Result<()> {
    let path = prefs_path(data);
    let mut prefs = Prefs::load(&path);
    prefs.session_notes = notes.clone();
    prefs.save(&path)?;
    Ok(())
}

pub fn set(data: &Path, session: SessionId, note: &str) -> Result<bool> {
    let Some(note) = normalize_note(note) else {
        return clear(data, session);
    };
    let mut notes = load(data);
    if notes.get(&session) == Some(&note) {
        return Ok(false);
    }
    notes.insert(session, note);
    save(data, &notes)?;
    Ok(true)
}

pub fn clear(data: &Path, session: SessionId) -> Result<bool> {
    let mut notes = load(data);
    if notes.remove(&session).is_none() {
        return Ok(false);
    }
    save(data, &notes)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_round_trip_through_shared_preferences() {
        let dir = tempfile::tempdir().unwrap();
        let session = SessionId::random();
        assert!(set(dir.path(), session, "  investigate\n billing  ").unwrap());
        assert_eq!(
            load(dir.path()).get(&session).map(String::as_str),
            Some("investigate billing")
        );
        assert!(!set(dir.path(), session, "investigate billing").unwrap());
        assert!(clear(dir.path(), session).unwrap());
        assert!(!clear(dir.path(), session).unwrap());
        assert!(load(dir.path()).is_empty());
    }
}

use eyre::{Context as _, Result, bail};
use hl_core::SessionId;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct SessionNotes {
    #[serde(default)]
    notes: BTreeMap<SessionId, String>,
}

fn notes_path(data: &Path) -> std::path::PathBuf {
    data.join("session-notes.toml")
}

fn read(data: &Path) -> Result<SessionNotes> {
    let path = notes_path(data);
    if !path.exists() {
        return Ok(SessionNotes::default());
    }
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("could not read {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("could not parse {}", path.display()))
}

pub fn load(data: &Path) -> BTreeMap<SessionId, String> {
    read(data)
        .unwrap_or_default()
        .notes
        .into_iter()
        .filter(|(_, note)| !note.trim().is_empty())
        .collect()
}

fn save(data: &Path, notes: &BTreeMap<SessionId, String>) -> Result<()> {
    std::fs::create_dir_all(data)?;
    let text = toml::to_string_pretty(&SessionNotes {
        notes: notes.clone(),
    })?;
    let path = notes_path(data);
    let temporary = data.join(".session-notes.toml.tmp");
    std::fs::write(&temporary, text)?;
    std::fs::rename(temporary, path)?;
    Ok(())
}

pub fn set(data: &Path, session: SessionId, note: &str) -> Result<()> {
    let note = note.trim();
    if note.is_empty() {
        bail!("session notes cannot be empty");
    }
    if note.len() > 4096 {
        bail!("session notes must be at most 4096 bytes");
    }
    let mut notes = load(data);
    notes.insert(session, note.to_owned());
    save(data, &notes)
}

pub fn remove(data: &Path, session: SessionId) -> Result<bool> {
    let mut notes = load(data);
    let removed = notes.remove(&session).is_some();
    if removed {
        save(data, &notes)?;
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_round_trip_through_shared_preferences() {
        let dir = tempfile::tempdir().unwrap();
        let session = SessionId::random();
        set(dir.path(), session, " investigate flaky retry ").unwrap();
        assert_eq!(load(dir.path())[&session], "investigate flaky retry");
        assert!(remove(dir.path(), session).unwrap());
        assert!(!remove(dir.path(), session).unwrap());
        assert!(load(dir.path()).is_empty());
    }
}

use crate::prefs::Prefs;
use eyre::Result;
use hl_core::SessionId;
use std::collections::BTreeSet;
use std::path::Path;

fn prefs_path(data: &Path) -> std::path::PathBuf {
    data.join("prefs.toml")
}

pub fn load(data: &Path) -> BTreeSet<SessionId> {
    Prefs::load(&prefs_path(data))
        .pinned_sessions
        .into_iter()
        .collect()
}

fn save(data: &Path, pinned: &BTreeSet<SessionId>) -> Result<()> {
    let path = prefs_path(data);
    let mut prefs = Prefs::load(&path);
    prefs.pinned_sessions = pinned.iter().copied().collect();
    prefs.save(&path)?;
    Ok(())
}

pub fn pin(data: &Path, session: SessionId) -> Result<bool> {
    let mut pinned = load(data);
    let added = pinned.insert(session);
    if added {
        save(data, &pinned)?;
    }
    Ok(added)
}

pub fn unpin(data: &Path, session: SessionId) -> Result<bool> {
    let mut pinned = load(data);
    let removed = pinned.remove(&session);
    if removed {
        save(data, &pinned)?;
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_round_trip_through_shared_preferences() {
        let dir = tempfile::tempdir().unwrap();
        let session = SessionId::random();
        assert!(pin(dir.path(), session).unwrap());
        assert!(!pin(dir.path(), session).unwrap());
        assert!(load(dir.path()).contains(&session));
        assert!(unpin(dir.path(), session).unwrap());
        assert!(!unpin(dir.path(), session).unwrap());
        assert!(load(dir.path()).is_empty());
    }
}

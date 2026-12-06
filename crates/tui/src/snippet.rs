use eyre::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Snippets {
    #[serde(default)]
    pub snippets: BTreeMap<String, String>,
}

pub fn config_path(config: &Path) -> PathBuf {
    config.join("snippets.toml")
}

pub fn load(config: &Path) -> Result<Snippets> {
    let path = config_path(config);
    if !path.exists() {
        return Ok(Snippets::default());
    }
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("could not read {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("could not parse {}", path.display()))
}

fn save(config: &Path, snippets: &Snippets) -> Result<()> {
    std::fs::create_dir_all(config)?;
    let text = toml::to_string_pretty(snippets)?;
    let path = config_path(config);
    let temporary = config.join(".snippets.toml.tmp");
    std::fs::write(&temporary, text)?;
    std::fs::rename(temporary, path)?;
    Ok(())
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

pub fn add(config: &Path, name: &str, text: &str, force: bool) -> Result<()> {
    if !valid_name(name) {
        bail!("snippet names may contain only letters, numbers, dots, dashes, and underscores");
    }
    if text.is_empty() {
        bail!("snippet text cannot be empty");
    }
    let mut snippets = load(config)?;
    if snippets.snippets.contains_key(name) && !force {
        bail!("snippet {name} already exists; pass --force to replace it");
    }
    snippets.snippets.insert(name.to_owned(), text.to_owned());
    save(config, &snippets)
}

pub fn get(config: &Path, name: &str) -> Result<String> {
    load(config)?
        .snippets
        .get(name)
        .cloned()
        .ok_or_else(|| eyre::eyre!("no snippet named {name}"))
}

pub fn remove(config: &Path, name: &str) -> Result<bool> {
    let mut snippets = load(config)?;
    let removed = snippets.snippets.remove(name).is_some();
    if removed {
        save(config, &snippets)?;
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippets_round_trip_and_validate_names() {
        let dir = tempfile::tempdir().unwrap();
        add(dir.path(), "review", "review the diff", false).unwrap();
        assert_eq!(get(dir.path(), "review").unwrap(), "review the diff");
        assert!(add(dir.path(), "review", "again", false).is_err());
        add(dir.path(), "review", "again", true).unwrap();
        assert_eq!(get(dir.path(), "review").unwrap(), "again");
        assert!(valid_name("release-check.1"));
        assert!(!valid_name("bad/name"));
        assert!(remove(dir.path(), "review").unwrap());
        assert!(!remove(dir.path(), "review").unwrap());
    }
}

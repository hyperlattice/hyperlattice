use crate::client::parse_ssh_endpoint;
use eyre::{Context as _, Result, bail};
use fs4::fs_std::FileExt as _;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteHost {
    pub endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RemoteHostInfo {
    pub name: String,
    pub endpoint: String,
    pub token_configured: bool,
}

pub fn hosts_dir(config: &Path) -> PathBuf {
    config.join("hosts")
}

fn validate_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 128
        || matches!(name, "." | "..")
        || !name.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
    {
        bail!("host names may contain ASCII letters, numbers, dots, underscores, and hyphens");
    }
    Ok(())
}

fn validate_endpoint(endpoint: &str) -> Result<()> {
    if endpoint.starts_with("ssh://") {
        parse_ssh_endpoint(endpoint)?;
        return Ok(());
    }
    let address = endpoint.strip_prefix("tcp://").unwrap_or(endpoint);
    let valid_tcp = address.rsplit_once(':').is_some_and(|(host, port)| {
        !host.is_empty() && !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit())
    }) && !address
        .bytes()
        .any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace());
    if !valid_tcp {
        bail!("host endpoint must be ssh://[user@]host[:port][/addr:port] or tcp://host:port");
    }
    Ok(())
}

fn lock_hosts(config: &Path) -> Result<std::fs::File> {
    let directory = hosts_dir(config);
    std::fs::create_dir_all(&directory)?;
    let mut options = std::fs::OpenOptions::new();
    options.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options.open(directory.join(".lock"))?;
    file.lock_exclusive()?;
    Ok(file)
}

fn host_path(config: &Path, name: &str) -> PathBuf {
    hosts_dir(config).join(format!("{name}.toml"))
}

fn read_host(path: &Path) -> Result<RemoteHost> {
    let bytes = std::fs::read(path)
        .with_context(|| format!("could not read host registry entry {}", path.display()))?;
    toml::from_slice(&bytes)
        .with_context(|| format!("invalid host registry entry {}", path.display()))
}

pub fn load_hosts(config: &Path) -> Result<BTreeMap<String, RemoteHost>> {
    let mut hosts = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(hosts_dir(config)) else {
        return Ok(hosts);
    };
    for entry in entries {
        let path = entry?.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("toml") {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|name| name.to_str()) else {
            continue;
        };
        if validate_name(name).is_err() {
            continue;
        }
        hosts.insert(name.to_owned(), read_host(&path)?);
    }
    Ok(hosts)
}

fn write_host(config: &Path, name: &str, host: &RemoteHost) -> Result<()> {
    let directory = hosts_dir(config);
    std::fs::create_dir_all(&directory)?;
    let path = host_path(config, name);
    let tmp = directory.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4()));
    let bytes = toml::to_string(host)?.into_bytes();
    {
        let mut options = std::fs::OpenOptions::new();
        options.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, &path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

pub fn add_host(
    config: &Path,
    name: &str,
    endpoint: &str,
    token: Option<String>,
    replace: bool,
) -> Result<()> {
    validate_name(name)?;
    validate_endpoint(endpoint)?;
    let _lock = lock_hosts(config)?;
    if host_path(config, name).exists() && !replace {
        bail!("host {name} already exists; use --replace to update it");
    }
    write_host(
        config,
        name,
        &RemoteHost {
            endpoint: endpoint.to_owned(),
            token,
        },
    )
}

pub fn remove_host(config: &Path, name: &str) -> Result<()> {
    validate_name(name)?;
    let _lock = lock_hosts(config)?;
    let path = host_path(config, name);
    if !path.exists() {
        bail!("unknown host {name}");
    }
    std::fs::remove_file(path)?;
    Ok(())
}

pub fn resolve_host(config: &Path, name: &str) -> Result<RemoteHost> {
    validate_name(name)?;
    let path = host_path(config, name);
    if !path.exists() {
        bail!("unknown host {name}");
    }
    read_host(&path)
}

pub fn host_infos(hosts: &BTreeMap<String, RemoteHost>) -> Vec<RemoteHostInfo> {
    hosts
        .iter()
        .map(|(name, host)| RemoteHostInfo {
            name: name.clone(),
            endpoint: host.endpoint.clone(),
            token_configured: host.token.is_some(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_round_trip_without_exposing_tokens_in_info() {
        let temp = tempfile::tempdir().unwrap();
        add_host(
            temp.path(),
            "builder",
            "ssh://builder@example.com:2222/127.0.0.1:7411",
            Some("secret".into()),
            false,
        )
        .unwrap();
        let hosts = load_hosts(temp.path()).unwrap();
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts["builder"].token.as_deref(), Some("secret"));
        assert_eq!(
            resolve_host(temp.path(), "builder").unwrap().endpoint,
            "ssh://builder@example.com:2222/127.0.0.1:7411"
        );
        let info = host_infos(&hosts);
        assert_eq!(info[0].name, "builder");
        assert!(info[0].token_configured);
        remove_host(temp.path(), "builder").unwrap();
        assert!(load_hosts(temp.path()).unwrap().is_empty());
    }

    #[test]
    fn concurrent_replacements_do_not_fail_or_corrupt_entries() {
        let temp = tempfile::tempdir().unwrap();
        let mut threads = Vec::new();
        for index in 0..16 {
            let config = temp.path().to_path_buf();
            threads.push(std::thread::spawn(move || {
                add_host(
                    &config,
                    "builder",
                    "tcp://127.0.0.1:7411",
                    Some(format!("token-{index}")),
                    true,
                )
                .unwrap();
            }));
        }
        for thread in threads {
            thread.join().unwrap();
        }
        let host = resolve_host(temp.path(), "builder").unwrap();
        assert!(host.token.unwrap().starts_with("token-"));
    }

    #[test]
    fn invalid_names_and_endpoints_are_rejected() {
        let temp = tempfile::tempdir().unwrap();
        assert!(add_host(temp.path(), "bad/name", "ssh://example.com", None, false).is_err());
        assert!(add_host(temp.path(), "..", "ssh://example.com", None, false).is_err());
        assert!(add_host(temp.path(), "bad", "ssh://", None, false).is_err());
        assert!(add_host(temp.path(), "bad", "tcp://missing-port", None, false).is_err());
        assert!(add_host(temp.path(), "bad", "tcp://127.0.0.1:", None, false).is_err());
        assert!(add_host(temp.path(), "bad", "tcp://127.0.0.1:notaport", None, false).is_err());
        assert!(
            add_host(
                temp.path(),
                "bad",
                "tcp://127.0.0.1:7411\u{1b}",
                None,
                false
            )
            .is_err()
        );
        assert!(add_host(temp.path(), "bad", "tcp://127.0.0.1 :7411", None, false).is_err());
    }
}

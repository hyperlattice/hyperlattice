use crate::paths::Paths;
use clap::Subcommand;
use eyre::{Result, bail, eyre};
use hl_mux::client::MuxClient;
use hl_mux::wire::{Request, Response};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteHost {
    pub name: String,
    pub endpoint: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub repos: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_endpoint: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum HostsCommand {
    #[command(about = "Register a named SSH mux host")]
    Add {
        name: String,
        endpoint: String,
        #[arg(long = "tag")]
        tags: Vec<String>,
        #[arg(long = "repo")]
        repos: Vec<String>,
        #[arg(long, value_name = "ENDPOINT")]
        engine_endpoint: Option<String>,
    },
    #[command(visible_alias = "list", about = "List named SSH mux hosts")]
    Ls {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Check a named host's remote mux server")]
    Status { name: String },
    #[command(about = "Remove a named SSH mux host")]
    Remove { name: String },
}

fn hosts_file(paths: &Paths) -> std::path::PathBuf {
    paths.config.join("hosts.json")
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn load_path(path: &Path) -> Result<BTreeMap<String, RemoteHost>> {
    let Ok(bytes) = std::fs::read(path) else {
        return Ok(BTreeMap::new());
    };
    let hosts: Vec<RemoteHost> = serde_json::from_slice(&bytes)?;
    Ok(hosts
        .into_iter()
        .map(|host| (host.name.clone(), host))
        .collect())
}

pub fn load(paths: &Paths) -> Result<BTreeMap<String, RemoteHost>> {
    load_path(&hosts_file(paths))
}

fn save(paths: &Paths, hosts: &BTreeMap<String, RemoteHost>) -> Result<()> {
    std::fs::create_dir_all(&paths.config)?;
    let values: Vec<_> = hosts.values().collect();
    let bytes = serde_json::to_vec_pretty(&values)?;
    let tmp = paths.config.join("hosts.json.tmp");
    std::fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(tmp, hosts_file(paths))?;
    Ok(())
}

pub fn resolve(paths: &Paths, name: &str) -> Result<String> {
    load(paths)?
        .get(name)
        .map(|host| host.endpoint.clone())
        .ok_or_else(|| eyre!("remote host not found: {name}"))
}

pub async fn run(paths: &Paths, command: HostsCommand) -> Result<()> {
    match command {
        HostsCommand::Add {
            name,
            endpoint,
            tags,
            repos,
            engine_endpoint,
        } => {
            if !valid_name(&name) {
                bail!("host names may use ASCII letters, digits, '.', '_' and '-' only");
            }
            hl_mux::client::validate_ssh_endpoint(&endpoint)?;
            for capability in tags.iter().chain(&repos) {
                if capability.is_empty()
                    || capability.len() > 64
                    || !capability.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
                    })
                {
                    bail!(
                        "host tags and repos may use ASCII letters, digits, '.', '_' and '-' only"
                    );
                }
            }
            if let Some(engine_endpoint) = &engine_endpoint {
                hl_mux::client::validate_ssh_endpoint(engine_endpoint)?;
            }
            let mut hosts = load(paths)?;
            if hosts.contains_key(&name) {
                bail!("remote host already exists: {name}");
            }
            hosts.insert(
                name.clone(),
                RemoteHost {
                    name: name.clone(),
                    endpoint,
                    tags,
                    repos,
                    engine_endpoint,
                },
            );
            save(paths, &hosts)?;
            println!("added {name}");
        }
        HostsCommand::Ls { json } => {
            let hosts: Vec<_> = load(paths)?.into_values().collect();
            if json {
                println!("{}", serde_json::to_string_pretty(&hosts)?);
            } else {
                println!("NAME\tENDPOINT\tTAGS\tREPOS");
                for host in hosts {
                    println!(
                        "{}\t{}\t{}\t{}",
                        host.name,
                        host.endpoint,
                        host.tags.join(","),
                        host.repos.join(",")
                    );
                }
            }
        }
        HostsCommand::Status { name } => {
            let host = load(paths)?
                .get(&name)
                .cloned()
                .ok_or_else(|| eyre!("remote host not found: {name}"))?;
            let client = MuxClient::connect_ssh_existing(&host.endpoint).await?;
            let Response::ServerStatus(status) = client.request(Request::ServerStatus).await?
            else {
                bail!("unexpected remote mux response");
            };
            let memory = status
                .memory_bytes
                .map(|bytes| format!(", {} MiB", bytes / (1024 * 1024)))
                .unwrap_or_default();
            println!(
                "{name}: online ({}/{}, {} sessions, {}/{} panes active{}, hyperlattice-mux {}, tags={}, repos={})",
                status.os,
                status.arch,
                status.sessions,
                status.active_panes.unwrap_or(status.panes),
                status.panes,
                memory,
                status.version,
                if host.tags.is_empty() {
                    "-".into()
                } else {
                    host.tags.join(",")
                },
                if host.repos.is_empty() {
                    "-".into()
                } else {
                    host.repos.join(",")
                },
            );
        }
        HostsCommand::Remove { name } => {
            let mut hosts = load(paths)?;
            if hosts.remove(&name).is_none() {
                bail!("remote host not found: {name}");
            }
            save(paths, &hosts)?;
            println!("removed {name}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_round_trips_owner_only_file() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        let mut hosts = BTreeMap::new();
        hosts.insert(
            "builder".to_owned(),
            RemoteHost {
                name: "builder".into(),
                endpoint: "ssh://builder@example.com/127.0.0.1:7411".into(),
                tags: Vec::new(),
                repos: Vec::new(),
                engine_endpoint: None,
            },
        );
        save(&paths, &hosts).unwrap();
        let loaded = load(&paths).unwrap();
        assert_eq!(loaded["builder"].endpoint, hosts["builder"].endpoint);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(hosts_file(&paths))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[tokio::test]
    async fn add_and_remove_registry_entries() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        run(
            &paths,
            HostsCommand::Add {
                name: "builder".into(),
                endpoint: "ssh://builder@example.com:2222/127.0.0.1:7411".into(),
                tags: vec!["linux".into()],
                repos: vec!["hyperlattice".into()],
                engine_endpoint: None,
            },
        )
        .await
        .unwrap();
        assert!(
            run(
                &paths,
                HostsCommand::Add {
                    name: "builder".into(),
                    endpoint: "ssh://builder@example.com".into(),
                    tags: Vec::new(),
                    repos: Vec::new(),
                    engine_endpoint: None,
                },
            )
            .await
            .is_err()
        );
        assert_eq!(
            resolve(&paths, "builder").unwrap(),
            "ssh://builder@example.com:2222/127.0.0.1:7411"
        );
        let loaded = load(&paths).unwrap();
        assert_eq!(loaded["builder"].tags, ["linux"]);
        assert_eq!(loaded["builder"].repos, ["hyperlattice"]);
        run(
            &paths,
            HostsCommand::Remove {
                name: "builder".into(),
            },
        )
        .await
        .unwrap();
        assert!(resolve(&paths, "builder").is_err());
    }
}

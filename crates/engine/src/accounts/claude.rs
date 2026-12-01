use super::{Failure, Reading};
use hl_core::Identity;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

const API_KEY_FILE: &str = "api-key.toml";

#[derive(Serialize, Deserialize)]
struct ApiKeyFile {
    anthropic_api_key: String,
}

fn spawn_claude_status(
    program: &str,
    home: Option<&Path>,
    api_key: Option<&str>,
) -> std::io::Result<tokio::process::Child> {
    let mut command = Command::new(program);
    command
        .args(["auth", "status", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(home) = home {
        command.env("CLAUDE_CONFIG_DIR", home);
    }
    if let Some(key) = api_key {
        command.env("ANTHROPIC_API_KEY", key);
    } else if home.is_some() {
        command.env_remove("ANTHROPIC_API_KEY");
    }
    command.spawn()
}

pub(super) async fn read(home: Option<PathBuf>, api_key: Option<&str>) -> Result<Reading, Failure> {
    let child = match spawn_claude_status("claude", home.as_deref(), api_key) {
        #[cfg(windows)]
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match spawn_claude_status("claude.exe", home.as_deref(), api_key) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    spawn_claude_status("claude.cmd", home.as_deref(), api_key)
                }
                result => result,
            }
        }
        result => result,
    }
    .map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => Failure::Unavailable("Claude CLI not found"),
        _ => Failure::Unavailable("Could not start Claude"),
    })?;
    let output = child
        .wait_with_output()
        .await
        .map_err(|_| Failure::Unavailable("Could not read Claude status"))?;
    let value: Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| Failure::Unavailable("Invalid Claude status response"))?;
    parse_status(&value)
}

fn parse_status(value: &Value) -> Result<Reading, Failure> {
    if value["loggedIn"].as_bool() != Some(true) {
        return Err(Failure::SignedOut);
    }
    let auth_method = value["authMethod"].as_str().unwrap_or("");
    let email = value["email"]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .or_else(|| (auth_method == "api_key").then(|| "API key".to_owned()));
    let plan = value["subscriptionType"]
        .as_str()
        .or_else(|| value["orgName"].as_str())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .or_else(|| match auth_method {
            "api_key" => Some("API".to_owned()),
            "" | "none" => None,
            other => Some(other.to_owned()),
        });
    let identity = email.map(|email| Identity { email, plan });
    Ok(Reading {
        identity,
        windows: Vec::new(),
    })
}

pub(super) fn stored_api_key(directory: &Path) -> Option<String> {
    let text = std::fs::read_to_string(directory.join(API_KEY_FILE)).ok()?;
    let file = toml::from_str::<ApiKeyFile>(&text).ok()?;
    let key = file.anthropic_api_key.trim();
    (!key.is_empty()).then(|| key.to_owned())
}

pub(super) fn has_login(directory: &Path) -> bool {
    directory.join(".credentials.json").is_file() || stored_api_key(directory).is_some()
}

pub(super) async fn save_api_key(directory: &Path, key: &str) -> Result<(), &'static str> {
    let key = key.trim();
    if key.is_empty() || key.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("Paste the Anthropic API key on one line");
    }
    let serialized = toml::to_string(&ApiKeyFile {
        anthropic_api_key: key.to_owned(),
    })
    .map_err(|_| "Could not encode the Claude profile")?;
    let mut file = tempfile::NamedTempFile::new_in(directory)
        .map_err(|_| "Could not create the Claude profile")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    file.write_all(serialized.as_bytes())
        .map_err(|_| "Could not write the Claude profile")?;
    file.persist(directory.join(API_KEY_FILE))
        .map_err(|_| "Could not save the Claude profile")?;
    Ok(())
}

pub(super) fn check_home(path: &Path) -> Result<PathBuf, &'static str> {
    if !path.is_dir() {
        return Err("That folder does not exist");
    }
    let valid = path.join(".credentials.json").is_file()
        || path.join(API_KEY_FILE).is_file()
        || path.join("settings.json").is_file()
        || path.join(".claude.json").is_file()
        || path.join("projects").is_dir();
    if !valid {
        return Err(
            "That folder is not a Claude profile. It has no credentials, settings, or projects",
        );
    }
    Ok(path.to_owned())
}

pub(super) fn clear_credentials(directory: &Path) -> std::io::Result<()> {
    for name in [API_KEY_FILE, ".credentials.json"] {
        let path = directory.join(name);
        if path.exists() {
            std::fs::remove_file(path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_claude_auth_status_for_oauth_api_key_and_signed_out() {
        assert!(matches!(
            parse_status(&json!({"loggedIn": false, "authMethod": "none"})),
            Err(Failure::SignedOut)
        ));
        let api = parse_status(&json!({
            "loggedIn": true,
            "authMethod": "api_key",
            "apiKeySource": "ANTHROPIC_API_KEY"
        }))
        .unwrap();
        assert_eq!(api.identity.as_ref().unwrap().email, "API key");
        assert_eq!(api.identity.as_ref().unwrap().plan.as_deref(), Some("API"));

        let oauth = parse_status(&json!({
            "loggedIn": true,
            "authMethod": "claude.ai",
            "email": "dev@example.com",
            "subscriptionType": "max"
        }))
        .unwrap();
        assert_eq!(oauth.identity.as_ref().unwrap().email, "dev@example.com");
        assert_eq!(
            oauth.identity.as_ref().unwrap().plan.as_deref(),
            Some("max")
        );
    }

    #[tokio::test]
    async fn saves_reads_and_clears_claude_api_key() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!has_login(dir.path()));
        assert!(
            save_api_key(dir.path(), "bad key with spaces")
                .await
                .is_err()
        );
        save_api_key(dir.path(), "sk-ant-api03-test").await.unwrap();
        assert!(has_login(dir.path()));
        assert_eq!(
            stored_api_key(dir.path()).as_deref(),
            Some("sk-ant-api03-test")
        );
        assert!(check_home(dir.path()).is_ok());
        clear_credentials(dir.path()).unwrap();
        assert!(!has_login(dir.path()));
    }
}

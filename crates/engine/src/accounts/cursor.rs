use super::{Failure, Reading};
use hl_core::Identity;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

const API_KEY_FILE: &str = "api-key.toml";

#[derive(Serialize, Deserialize)]
struct ApiKeyFile {
    cursor_api_key: String,
}

fn spawn_cursor_command(
    args: &[&str],
    api_key: Option<&str>,
    isolated: bool,
) -> Result<tokio::process::Child, Failure> {
    let try_spawn = |program: &str| {
        let mut command = crate::process::command(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Some(key) = api_key {
            command.env("CURSOR_API_KEY", key);
            command.env_remove("CURSOR_AUTH_TOKEN");
        } else if isolated {
            command.env_remove("CURSOR_API_KEY");
            command.env_remove("CURSOR_AUTH_TOKEN");
        }
        command.spawn()
    };
    for program in ["cursor-agent", "agent"] {
        let mut names = vec![program.to_owned()];
        if cfg!(windows) {
            names.extend([format!("{program}.exe"), format!("{program}.cmd")]);
        }
        for name in names {
            match try_spawn(&name) {
                Ok(child) => return Ok(child),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(Failure::Unavailable("Could not start Cursor CLI")),
            }
        }
    }
    Err(Failure::Unavailable("Cursor CLI not found"))
}

pub(crate) fn resolve_cli_program() -> &'static str {
    let dirs: Vec<PathBuf> = crate::process::path_with_user_bins()
        .or_else(|| std::env::var_os("PATH"))
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    for program in ["cursor-agent", "agent"] {
        for dir in &dirs {
            if cfg!(windows) {
                for ext in ["exe", "cmd", "bat"] {
                    if dir.join(format!("{program}.{ext}")).is_file() {
                        return program;
                    }
                }
            } else {
                let candidate = dir.join(program);
                if candidate.is_file() {
                    return program;
                }
            }
        }
    }
    "agent"
}

pub(super) async fn read(api_key: Option<&str>, isolated: bool) -> Result<Reading, Failure> {
    let child = spawn_cursor_command(&["status", "--format", "json"], api_key, isolated)?;
    let output = child
        .wait_with_output()
        .await
        .map_err(|_| Failure::Unavailable("Could not read Cursor status"))?;
    let mut reading = if let Ok(value) = serde_json::from_slice::<Value>(&output.stdout) {
        parse_status_json(&value, api_key.is_some())?
    } else {
        parse_status_text(&String::from_utf8_lossy(&output.stdout), api_key.is_some())?
    };

    let needs_enrichment = reading
        .identity
        .as_ref()
        .is_none_or(|identity| identity.plan.is_none() || identity.email == "API key");
    if needs_enrichment
        && let Ok(about_child) =
            spawn_cursor_command(&["about", "--format", "json"], api_key, isolated)
        && let Ok(about_output) = about_child.wait_with_output().await
        && let Ok(about) = serde_json::from_slice::<Value>(&about_output.stdout)
    {
        enrich_from_about(&mut reading, &about);
    }

    Ok(reading)
}

fn non_empty_str(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

pub(crate) fn parse_status_json(value: &Value, api_key: bool) -> Result<Reading, Failure> {
    let authenticated = value["isAuthenticated"].as_bool().unwrap_or_else(|| {
        value["status"]
            .as_str()
            .is_some_and(|status| status.eq_ignore_ascii_case("authenticated"))
    });
    if !authenticated {
        return Err(Failure::SignedOut);
    }
    let email = non_empty_str(&value["userEmail"])
        .or_else(|| non_empty_str(&value["email"]))
        .or_else(|| value.pointer("/userInfo/email").and_then(non_empty_str))
        .or_else(|| api_key.then(|| "API key".to_owned()));
    let plan = non_empty_str(&value["subscriptionTier"])
        .or_else(|| non_empty_str(&value["plan"]))
        .or_else(|| {
            value
                .pointer("/userInfo/subscriptionTier")
                .and_then(non_empty_str)
        })
        .or_else(|| api_key.then(|| "API".to_owned()));
    let identity = email.map(|email| Identity { email, plan });
    Ok(Reading {
        identity,
        windows: Vec::new(),
    })
}

fn parse_status_text(text: &str, api_key: bool) -> Result<Reading, Failure> {
    let lower = text.to_ascii_lowercase();
    if lower.contains("not logged in") || lower.contains("unauthenticated") {
        return Err(Failure::SignedOut);
    }
    if !lower.contains("logged in") && !lower.contains("authenticated") {
        return Err(Failure::Unavailable("Invalid Cursor status response"));
    }
    let email = text
        .split_whitespace()
        .find(|token| token.contains('@') && token.contains('.'))
        .map(|token| token.trim_matches(|ch: char| ",.;:()[]<>\"'".contains(ch)))
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .or_else(|| api_key.then(|| "API key".to_owned()));
    let plan = api_key.then(|| "API".to_owned());
    Ok(Reading {
        identity: email.map(|email| Identity { email, plan }),
        windows: Vec::new(),
    })
}

fn enrich_from_about(reading: &mut Reading, about: &Value) {
    let email = non_empty_str(&about["userEmail"]).or_else(|| non_empty_str(&about["email"]));
    let plan = non_empty_str(&about["subscriptionTier"]).or_else(|| non_empty_str(&about["plan"]));
    match &mut reading.identity {
        Some(identity) => {
            if identity.email == "API key"
                && let Some(email) = email
            {
                identity.email = email;
            }
            if identity.plan.is_none() || identity.plan.as_deref() == Some("API") && plan.is_some()
            {
                identity.plan = plan;
            }
        }
        None => {
            if let Some(email) = email {
                reading.identity = Some(Identity { email, plan });
            }
        }
    }
}

pub(super) fn stored_api_key(directory: &Path) -> Option<String> {
    let text = std::fs::read_to_string(directory.join(API_KEY_FILE)).ok()?;
    let file = toml::from_str::<ApiKeyFile>(&text).ok()?;
    let key = file.cursor_api_key.trim();
    (!key.is_empty()).then(|| key.to_owned())
}

pub(super) fn has_login(directory: &Path) -> bool {
    stored_api_key(directory).is_some()
}

pub(super) fn has_default_credentials() -> bool {
    if std::env::var_os("CURSOR_API_KEY").is_some_and(|key| !key.is_empty())
        || std::env::var_os("CURSOR_AUTH_TOKEN").is_some_and(|key| !key.is_empty())
    {
        return true;
    }
    let mut candidates = Vec::new();
    if let Some(dir) = std::env::var_os("CURSOR_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
        candidates.push(PathBuf::from(dir).join("auth.json"));
    }
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".cursor").join("auth.json"));
        candidates.push(home.join(".config").join("cursor").join("auth.json"));
    }
    if let Some(config) = dirs::config_dir() {
        candidates.push(config.join("cursor").join("auth.json"));
        candidates.push(config.join("Cursor").join("auth.json"));
    }
    candidates.into_iter().any(|path| path.is_file())
}

pub(super) async fn save_api_key(directory: &Path, key: &str) -> Result<(), &'static str> {
    let key = key.trim();
    if key.is_empty() || key.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("Paste the Cursor API key on one line");
    }
    let serialized = toml::to_string(&ApiKeyFile {
        cursor_api_key: key.to_owned(),
    })
    .map_err(|_| "Could not encode the Cursor profile")?;
    let mut file = tempfile::NamedTempFile::new_in(directory)
        .map_err(|_| "Could not create the Cursor profile")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    file.write_all(serialized.as_bytes())
        .map_err(|_| "Could not write the Cursor profile")?;
    file.persist(directory.join(API_KEY_FILE))
        .map_err(|_| "Could not save the Cursor profile")?;
    Ok(())
}

pub(super) fn clear_credentials(directory: &Path) -> std::io::Result<()> {
    let path = directory.join(API_KEY_FILE);
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_cursor_status_json_variants_and_signed_out() {
        assert!(matches!(
            parse_status_json(
                &json!({"status": "unauthenticated", "isAuthenticated": false, "message": "Not logged in"}),
                false
            ),
            Err(Failure::SignedOut)
        ));
        assert!(matches!(
            parse_status_json(
                &json!({"status": "unauthenticated", "message": "Not logged in"}),
                false
            ),
            Err(Failure::SignedOut)
        ));

        let online = parse_status_json(
            &json!({"isAuthenticated": true, "userEmail": "ada@example.com", "message": "Logged in"}),
            false,
        )
        .unwrap();
        assert_eq!(online.identity.as_ref().unwrap().email, "ada@example.com");
        assert_eq!(online.identity.as_ref().unwrap().plan, None);

        let nested = parse_status_json(
            &json!({
                "status": "authenticated",
                "isAuthenticated": true,
                "userInfo": { "email": "dev@cursor.sh", "subscriptionTier": "pro" }
            }),
            false,
        )
        .unwrap();
        assert_eq!(nested.identity.as_ref().unwrap().email, "dev@cursor.sh");
        assert_eq!(
            nested.identity.as_ref().unwrap().plan.as_deref(),
            Some("pro")
        );

        let mut offline = parse_status_json(
            &json!({"isAuthenticated": true, "message": "Logged in (unable to fetch user details)"}),
            false,
        )
        .unwrap();
        assert!(offline.identity.is_none());
        enrich_from_about(
            &mut offline,
            &json!({"userEmail": "ada@example.com", "subscriptionTier": "ultra"}),
        );
        assert_eq!(offline.identity.as_ref().unwrap().email, "ada@example.com");
        assert_eq!(
            offline.identity.as_ref().unwrap().plan.as_deref(),
            Some("ultra")
        );

        let api = parse_status_json(&json!({"isAuthenticated": true}), true).unwrap();
        assert_eq!(api.identity.as_ref().unwrap().email, "API key");
        assert_eq!(api.identity.as_ref().unwrap().plan.as_deref(), Some("API"));
    }

    #[test]
    fn parses_cursor_status_plain_text_fallback() {
        assert!(matches!(
            parse_status_text("Not logged in. Run `agent login`.", false),
            Err(Failure::SignedOut)
        ));
        let reading = parse_status_text("Logged in as ada@example.com\n", false).unwrap();
        assert_eq!(reading.identity.as_ref().unwrap().email, "ada@example.com");
    }

    #[tokio::test]
    async fn saves_reads_and_clears_cursor_api_key() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!has_login(dir.path()));
        assert!(
            save_api_key(dir.path(), "bad key with spaces")
                .await
                .is_err()
        );
        save_api_key(dir.path(), "key_test_cursor_123")
            .await
            .unwrap();
        assert!(has_login(dir.path()));
        assert_eq!(
            stored_api_key(dir.path()).as_deref(),
            Some("key_test_cursor_123")
        );
        clear_credentials(dir.path()).unwrap();
        assert!(!has_login(dir.path()));
    }
}

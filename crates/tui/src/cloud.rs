use crate::paths::Paths;
use clap::Subcommand;
use eyre::{Result, bail, eyre};
use hl_core::ProviderId;
use hl_engine::accounts;
use serde_json::{Value, json};
use std::io::Read as _;
use std::time::Duration;

const API_ROOT: &str = "https://api.devin.ai";

#[derive(Debug, Subcommand)]
pub enum CloudCommand {
    #[command(about = "Start a cloud Devin session")]
    Run {
        prompt: String,
        #[arg(long, help = "Devin account slug, label, or provider name")]
        account: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        tag: Vec<String>,
        #[arg(long, help = "Maximum ACUs the cloud session may consume")]
        max_acu: Option<u64>,
        #[arg(long)]
        unlisted: bool,
        #[arg(
            long,
            help = "Wait until the session finishes, expires, or becomes blocked"
        )]
        wait: bool,
        #[arg(long, help = "Seconds to wait before giving up")]
        timeout: Option<u64>,
        #[arg(long)]
        json: bool,
    },
    #[command(visible_alias = "list", about = "List cloud Devin sessions")]
    Ls {
        #[arg(long, help = "Devin account slug, label, or provider name")]
        account: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        tag: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Show a cloud Devin session")]
    Status {
        session: String,
        #[arg(long, help = "Devin account slug, label, or provider name")]
        account: Option<String>,
        #[arg(long, default_value_t = 3, help = "Number of recent messages to print")]
        messages: usize,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Send a follow-up message to a running cloud session")]
    Send {
        session: String,
        message: String,
        #[arg(long, help = "Devin account slug, label, or provider name")]
        account: Option<String>,
    },
    #[command(about = "Terminate an active cloud session")]
    Stop {
        session: String,
        #[arg(long, help = "Devin account slug, label, or provider name")]
        account: Option<String>,
    },
    #[command(about = "Wait for a cloud session to finish, expire, or become blocked")]
    Wait {
        session: String,
        #[arg(long, help = "Devin account slug, label, or provider name")]
        account: Option<String>,
        #[arg(long, help = "Seconds to wait before giving up")]
        timeout: Option<u64>,
        #[arg(long)]
        json: bool,
    },
}

struct CloudAccount {
    credential: String,
}

pub async fn run(paths: Paths, adopt: bool, command: CloudCommand) -> Result<()> {
    match command {
        CloudCommand::Run {
            prompt,
            account,
            title,
            tag,
            max_acu,
            unlisted,
            wait,
            timeout,
            json,
        } => {
            let prompt = if prompt == "-" {
                let mut input = String::new();
                std::io::stdin().read_to_string(&mut input)?;
                input
            } else {
                prompt
            };
            if prompt.trim().is_empty() {
                bail!("the cloud prompt is empty");
            }
            if prompt.chars().count() > 30_000 {
                bail!("cloud prompts are limited to 30,000 characters");
            }
            let account = cloud_account(&paths, adopt, account.as_deref())?;
            let mut body = json!({"prompt": prompt});
            if let Some(title) = title {
                body["title"] = Value::String(title);
            }
            if !tag.is_empty() {
                body["tags"] = json!(tag);
            }
            if let Some(max_acu) = max_acu {
                body["max_acu_limit"] = json!(max_acu);
            }
            if unlisted {
                body["unlisted"] = json!(true);
            }
            let created =
                api_request("POST", "/v1/sessions", &account.credential, Some(body)).await?;
            if wait {
                let session = created["session_id"]
                    .as_str()
                    .ok_or_else(|| eyre!("cloud response did not include a session id"))?;
                if !json {
                    println!("{}", created["url"].as_str().unwrap_or_default());
                    println!("{session}");
                }
                let final_status = wait_for_session(&account, session, timeout).await?;
                if json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "created": created,
                            "final": final_status,
                        }))?
                    );
                } else {
                    print_status(&final_status, 3);
                }
            } else if json {
                println!("{}", serde_json::to_string_pretty(&created)?);
            } else {
                println!("{}", created["url"].as_str().unwrap_or_default());
                println!("{}", created["session_id"].as_str().unwrap_or_default());
            }
        }
        CloudCommand::Ls {
            account,
            limit,
            tag,
            json,
        } => {
            let account = cloud_account(&paths, adopt, account.as_deref())?;
            let mut query = format!("?limit={limit}");
            for tag in tag {
                query.push_str("&tags=");
                query.push_str(&percent_encode(&tag));
            }
            let response = api_request(
                "GET",
                &format!("/v1/sessions{query}"),
                &account.credential,
                None,
            )
            .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&response)?);
            } else {
                println!("STATUS\tUPDATED\tTITLE\tSESSION");
                for session in response["sessions"].as_array().into_iter().flatten() {
                    println!(
                        "{}\t{}\t{}\t{}",
                        display_status(session),
                        session["updated_at"].as_str().unwrap_or("-"),
                        session["title"].as_str().unwrap_or("-"),
                        session["session_id"].as_str().unwrap_or("-"),
                    );
                }
            }
        }
        CloudCommand::Status {
            session,
            account,
            messages,
            json,
        } => {
            let account = cloud_account(&paths, adopt, account.as_deref())?;
            let response = session_status(&account, &session).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&response)?);
            } else {
                print_status(&response, messages);
            }
        }
        CloudCommand::Send {
            session,
            message,
            account,
        } => {
            let account = cloud_account(&paths, adopt, account.as_deref())?;
            api_request(
                "POST",
                &format!(
                    "/v1/sessions/{}/message",
                    percent_encode(normalize_session_id(&session))
                ),
                &account.credential,
                Some(json!({"message": message})),
            )
            .await?;
        }
        CloudCommand::Stop { session, account } => {
            let account = cloud_account(&paths, adopt, account.as_deref())?;
            api_request(
                "DELETE",
                &format!(
                    "/v1/sessions/{}",
                    percent_encode(normalize_session_id(&session))
                ),
                &account.credential,
                None,
            )
            .await?;
            println!("{}", normalize_session_id(&session));
        }
        CloudCommand::Wait {
            session,
            account,
            timeout,
            json,
        } => {
            let account = cloud_account(&paths, adopt, account.as_deref())?;
            let response = wait_for_session(&account, &session, timeout).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&response)?);
            } else {
                print_status(&response, 3);
            }
        }
    }
    Ok(())
}

fn cloud_account(paths: &Paths, adopt: bool, wanted: Option<&str>) -> Result<CloudAccount> {
    let profiles = accounts::Profiles::load(paths.data.clone(), adopt);
    let records: Vec<_> = profiles
        .accounts()
        .iter()
        .filter(|record| record.provider == ProviderId::Devin)
        .filter(|record| {
            wanted.is_none_or(|wanted| {
                record.slug.eq_ignore_ascii_case(wanted)
                    || record.label.eq_ignore_ascii_case(wanted)
                    || record.provider.slug().eq_ignore_ascii_case(wanted)
            })
        })
        .collect();
    if records.len() > 1 && wanted.is_some_and(|wanted| wanted.eq_ignore_ascii_case("devin")) {
        bail!("choose a Devin account slug instead of the provider name");
    }
    let record = if wanted.is_none() {
        records
            .iter()
            .find(|record| profiles.devin_credential(record.id).is_some())
            .or_else(|| records.first())
    } else {
        records.first()
    }
    .ok_or_else(|| match wanted {
        Some(wanted) => eyre!("Devin account not found: {wanted}"),
        None => eyre!("no Devin account is configured"),
    })?;
    let credential = profiles.devin_credential(record.id).ok_or_else(|| {
        eyre!(
            "Devin account {} is signed out; connect it before starting cloud sessions",
            record.slug
        )
    })?;
    Ok(CloudAccount { credential })
}

async fn session_status(account: &CloudAccount, session: &str) -> Result<Value> {
    api_request(
        "GET",
        &format!(
            "/v1/sessions/{}",
            percent_encode(normalize_session_id(session))
        ),
        &account.credential,
        None,
    )
    .await
}

async fn wait_for_session(
    account: &CloudAccount,
    session: &str,
    timeout_seconds: Option<u64>,
) -> Result<Value> {
    let started = std::time::Instant::now();
    loop {
        let status = session_status(account, session).await?;
        if is_terminal_cloud_status(&status) {
            return Ok(status);
        }
        if timeout_seconds.is_some_and(|timeout| started.elapsed().as_secs() >= timeout) {
            bail!("cloud session did not reach a terminal state before the timeout");
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

fn is_terminal_cloud_status(status: &Value) -> bool {
    let state = status["status_enum"].as_str().or(status["status"].as_str());
    state.is_some_and(|state| {
        matches!(
            state,
            "finished" | "expired" | "blocked" | "suspended" | "stopped" | "failed"
        )
    })
}

fn normalize_session_id(value: &str) -> &str {
    value
        .trim()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(value)
}

fn display_status(session: &Value) -> &str {
    session["status_enum"]
        .as_str()
        .or(session["status"].as_str())
        .unwrap_or("-")
}

fn print_status(session: &Value, messages: usize) {
    println!("status: {}", display_status(session));
    println!("session: {}", session["session_id"].as_str().unwrap_or("-"));
    if let Some(title) = session["title"].as_str() {
        println!("title: {title}");
    }
    if let Some(updated) = session["updated_at"].as_str() {
        println!("updated: {updated}");
    }
    if let Some(url) = session["pull_request"]["url"].as_str() {
        println!("pull request: {url}");
    }
    let all = session["messages"].as_array();
    let start = all.map_or(0, |items| items.len().saturating_sub(messages));
    if let Some(items) = all {
        for message in &items[start..] {
            let kind = message["type"].as_str().unwrap_or("message");
            let text = message["message"].as_str().unwrap_or_default();
            let text = text.lines().next().unwrap_or_default();
            let text = if text.chars().count() > 140 {
                format!("{}…", text.chars().take(140).collect::<String>())
            } else {
                text.to_owned()
            };
            println!("{kind}: {text}");
        }
    }
}

async fn api_request(
    method: &str,
    path: &str,
    credential: &str,
    body: Option<Value>,
) -> Result<Value> {
    if credential
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '"' | '\\'))
    {
        bail!("the Devin credential cannot be used in a curl configuration");
    }
    let temp = tempfile::tempdir()?;
    let config_path = temp.path().join("curl.conf");
    let mut config = format!(
        "header = \"Authorization: Bearer {credential}\"\nheader = \"Accept: application/json\"\n"
    );
    if let Some(body) = body {
        let path = temp.path().join("payload.json");
        std::fs::write(&path, serde_json::to_vec(&body)?)?;
        config.push_str("header = \"Content-Type: application/json\"\n");
        config.push_str(&format!("data-binary = \"@{}\"\n", path.display()));
    }
    std::fs::write(&config_path, config)?;
    let url = format!("{}{}", API_ROOT, path);
    let mut command = tokio::process::Command::new(if cfg!(windows) { "curl.exe" } else { "curl" });
    command
        .args([
            "--disable",
            "--silent",
            "--proto",
            "=https",
            "--max-time",
            "30",
            "--max-filesize",
            "33554432",
            "--config",
        ])
        .arg(&config_path)
        .args(["--write-out", "\n%{http_code}", "-X", method])
        .arg(&url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let output = command.output().await?;
    if !output.status.success() {
        bail!(
            "could not reach the cloud API: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let split = output
        .stdout
        .iter()
        .rposition(|byte| *byte == b'\n')
        .ok_or_else(|| eyre!("invalid cloud API response"))?;
    let (data, status) = output.stdout.split_at(split);
    let status: u16 = std::str::from_utf8(&status[1..])?
        .trim()
        .parse()
        .map_err(|_| eyre!("invalid cloud API status"))?;
    let value = if data.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(data)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(data).into_owned()))
    };
    if !(200..300).contains(&status) {
        let detail = value["detail"].as_str().unwrap_or_else(|| {
            if value.is_null() {
                "request failed"
            } else {
                "cloud API returned an error"
            }
        });
        bail!("cloud API error {status}: {detail}");
    }
    Ok(value)
}

fn percent_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_encoding_preserves_unreserved_characters() {
        assert_eq!(percent_encode("abc-DEF_123.~"), "abc-DEF_123.~");
        assert_eq!(percent_encode("a/b c"), "a%2Fb%20c");
    }

    #[test]
    fn terminal_cloud_states_are_recognized() {
        assert!(is_terminal_cloud_status(&json!({"status_enum":"finished"})));
        assert!(is_terminal_cloud_status(&json!({"status":"blocked"})));
        assert!(!is_terminal_cloud_status(&json!({"status_enum":"working"})));
    }

    #[test]
    fn session_urls_reduce_to_their_id() {
        assert_eq!(normalize_session_id("devin-abc"), "devin-abc");
        assert_eq!(
            normalize_session_id("https://app.devin.ai/sessions/devin-abc/"),
            "devin-abc"
        );
    }
}

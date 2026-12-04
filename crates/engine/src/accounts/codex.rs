use super::{Failure, Reading};
use chrono::DateTime;
use hl_core::{Identity, UsageWindow};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout};

struct Server {
    _child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    id: u32,
}

impl Server {
    async fn start(home: Option<PathBuf>) -> Result<Self, &'static str> {
        let command = |name: &str| {
            let mut command = crate::process::command(name);
            command
                .args(["app-server", "--listen", "stdio://"])
                .env_remove("CODEX_API_KEY")
                .env_remove("OPENAI_API_KEY")
                .env_remove("CODEX_ACCESS_TOKEN")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            if let Some(home) = &home {
                command
                    .env("CODEX_HOME", home)
                    .args(["-c", "cli_auth_credentials_store=\"file\""]);
            }
            command.spawn()
        };
        let mut child = match command("codex") {
            #[cfg(windows)]
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => command("codex.cmd"),
            result => result,
        }
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => "Codex CLI not found",
            _ => "Could not start Codex",
        })?;
        let stdin = child.stdin.take().ok_or("Could not open Codex input")?;
        let stdout = child.stdout.take().ok_or("Could not open Codex output")?;
        let mut server = Self {
            _child: child,
            stdin,
            lines: BufReader::new(stdout).lines(),
            id: 0,
        };
        server
            .request(
                "initialize",
                json!({
                    "clientInfo": {"name": "hyperlattice", "version": env!("CARGO_PKG_VERSION")}
                }),
            )
            .await?;
        server.send(json!({"method": "initialized"})).await?;
        Ok(server)
    }

    async fn send(&mut self, message: Value) -> Result<(), &'static str> {
        let mut bytes = message.to_string().into_bytes();
        bytes.push(b'\n');
        self.stdin
            .write_all(&bytes)
            .await
            .map_err(|_| "Codex disconnected")
    }

    async fn next(&mut self) -> Result<Value, &'static str> {
        let line = self
            .lines
            .next_line()
            .await
            .map_err(|_| "Could not read Codex response")?
            .ok_or("Codex stopped responding")?;
        serde_json::from_str(&line).map_err(|_| "Invalid Codex response")
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, &'static str> {
        self.id += 1;
        let id = self.id;
        let mut request = json!({"id": id, "method": method});
        if !params.is_null() {
            request["params"] = params;
        }
        self.send(request).await?;
        loop {
            let message = self.next().await?;
            if message["id"].as_u64() == Some(u64::from(id)) && message.get("method").is_none() {
                return message.get("result").cloned().ok_or("Codex request failed");
            }
        }
    }
}

pub(super) async fn read(home: Option<PathBuf>) -> Result<Reading, Failure> {
    let mut server = Server::start(home).await.map_err(Failure::Unavailable)?;
    let account = server
        .request("account/read", json!({"refreshToken": false}))
        .await
        .map_err(Failure::Unavailable)?;
    let account = account
        .get("account")
        .ok_or(Failure::Unavailable("Invalid Codex account response"))?;
    if account.is_null() {
        return Err(Failure::SignedOut);
    }
    let identity = account["email"]
        .as_str()
        .map(|email| Identity {
            email: email.to_owned(),
            plan: account["planType"].as_str().map(str::to_owned),
        })
        .or_else(|| {
            (account["type"] == "apiKey").then(|| Identity {
                email: "API key".to_owned(),
                plan: Some("API".to_owned()),
            })
        });
    let windows = if account["type"] == "chatgpt" {
        let limits = server
            .request("account/rateLimits/read", Value::Null)
            .await
            .map_err(|_| Failure::Unavailable("Could not read Codex limits"))?;
        windows(&limits)
    } else {
        Vec::new()
    };
    Ok(Reading { identity, windows })
}

fn windows(response: &Value) -> Vec<UsageWindow> {
    let limits = response
        .pointer("/rateLimitsByLimitId/codex")
        .filter(|limits| limits.is_object())
        .unwrap_or(&response["rateLimits"]);
    [("primary", "Short"), ("secondary", "Long")]
        .into_iter()
        .filter_map(|(key, fallback)| {
            let window = &limits[key];
            let used_pct = window["usedPercent"].as_f64()?.clamp(0.0, 100.0) as f32;
            let duration = window["windowDurationMins"]
                .as_u64()
                .filter(|value| *value > 0);
            let label = match duration {
                Some(minutes) if minutes % 1440 == 0 => format!("{}d", minutes / 1440),
                Some(minutes) if minutes % 60 == 0 => format!("{}h", minutes / 60),
                Some(minutes) => format!("{minutes}m"),
                None => fallback.to_owned(),
            };
            Some(UsageWindow {
                label,
                used_pct,
                resets_at: window["resetsAt"]
                    .as_i64()
                    .and_then(|time| DateTime::from_timestamp(time, 0)),
            })
        })
        .collect()
}

pub(super) async fn login(home: PathBuf, link: super::Link) -> Result<(), &'static str> {
    let mut server = Server::start(Some(home)).await?;
    let login = server
        .request("account/login/start", json!({"type": "chatgpt"}))
        .await?;
    let id = login["loginId"]
        .as_str()
        .ok_or("Codex did not start browser sign-in")?;
    let url = login["authUrl"]
        .as_str()
        .filter(|url| {
            url.starts_with("https://auth.openai.com/") && !url.contains(char::is_control)
        })
        .ok_or("Codex returned an unexpected sign-in URL")?;
    link(url.to_owned());
    let _ = open::that_detached(url);
    loop {
        let message = server.next().await?;
        if message["method"] == "account/login/completed" && message["params"]["loginId"] == id {
            return (message["params"]["success"] == true)
                .then_some(())
                .ok_or("Codex browser sign-in failed");
        }
    }
}

pub(super) async fn save_api_key(home: PathBuf, key: &str) -> Result<(), &'static str> {
    let key = key.trim();
    if key.is_empty() || key.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("Paste the OpenAI API key on one line");
    }
    let spawn = |name: &str| {
        let mut command = crate::process::command(name);
        command
            .args([
                "-c",
                "cli_auth_credentials_store=\"file\"",
                "login",
                "--with-api-key",
            ])
            .env("CODEX_HOME", &home)
            .env_remove("CODEX_API_KEY")
            .env_remove("OPENAI_API_KEY")
            .env_remove("CODEX_ACCESS_TOKEN")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        command.spawn()
    };
    let mut child = match spawn("codex") {
        #[cfg(windows)]
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => spawn("codex.cmd"),
        result => result,
    }
    .map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => "Codex CLI not found",
        _ => "Could not start Codex",
    })?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or("Could not open Codex login input")?;
    stdin
        .write_all(format!("{key}\n").as_bytes())
        .await
        .map_err(|_| "Could not send API key to Codex")?;
    drop(stdin);
    let status = child
        .wait()
        .await
        .map_err(|_| "Could not finish Codex API key login")?;
    status
        .success()
        .then_some(())
        .ok_or("Codex did not accept that API key")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_codex_subscription_windows_and_reset_times() {
        let windows = windows(&json!({"rateLimits": {
            "primary": {"usedPercent": 19, "windowDurationMins": 300, "resetsAt": 1800000000},
            "secondary": {"usedPercent": 72, "windowDurationMins": 10080}
        }}));
        assert_eq!(windows[0].label, "5h");
        assert_eq!(windows[0].resets_at.unwrap().timestamp(), 1800000000);
        assert_eq!(windows[1].label, "7d");
        assert_eq!(windows[1].used_pct, 72.0);
    }
}

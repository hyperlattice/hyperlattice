use super::{Failure, Reading};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::DateTime;
use hl_core::{Identity, UsageWindow};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use uuid::Uuid;

const SERVER: &str = "https://server.codeium.com";
const KNOWN_SERVERS: [&str; 2] = [SERVER, "https://server.self-serve.windsurf.com"];
const STATUS: &str = "/exa.seat_management_pb.SeatManagementService/GetUserStatus";
const TOKEN_URL: &str = "https://api.devin.ai/auth/cli/token";
const AUTHORIZE: &str = "https://app.devin.ai/auth/cli/continue";

#[derive(Serialize, Deserialize)]
struct Credentials {
    windsurf_api_key: String,
    api_server_url: String,
}

pub(super) fn default_credentials() -> Result<PathBuf, Failure> {
    dirs::data_dir()
        .map(|path| path.join("devin").join("credentials.toml"))
        .ok_or(Failure::Unavailable("Devin profile location unavailable"))
}

pub(super) async fn read(path: PathBuf, environment_fallback: bool) -> Result<Reading, Failure> {
    let environment_key = environment_fallback
        .then(|| std::env::var("WINDSURF_API_KEY").ok())
        .flatten()
        .filter(|key| !key.trim().is_empty());
    if let Some(key) = environment_key {
        return request_status(&Credentials {
            windsurf_api_key: key,
            api_server_url: SERVER.into(),
        })
        .await;
    }
    let data = tokio::fs::read_to_string(path).await.map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            Failure::SignedOut
        } else {
            Failure::Unavailable("Could not read Devin login")
        }
    })?;
    let credentials = toml::from_str::<Credentials>(&data)
        .map_err(|_| Failure::Unavailable("Devin login file is invalid"))?;
    request_status(&credentials).await
}

fn known_server(url: &str) -> Option<&'static str> {
    let url = url.trim_end_matches('/');
    KNOWN_SERVERS.iter().copied().find(|server| *server == url)
}

async fn request_status(credentials: &Credentials) -> Result<Reading, Failure> {
    let server = known_server(&credentials.api_server_url)
        .ok_or(Failure::Unavailable("Devin server is unsupported"))?;
    if credentials.windsurf_api_key.trim().is_empty() {
        return Err(Failure::SignedOut);
    }
    let output = crate::process::command("devin")
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|_| Failure::Unavailable("Devin CLI not found"))?;
    let version = std::str::from_utf8(&output.stdout)
        .ok()
        .and_then(|text| text.split_whitespace().nth(1))
        .filter(|version| {
            output.status.success() && version.chars().all(|c| c.is_ascii_digit() || c == '.')
        })
        .ok_or(Failure::Unavailable("Could not read Devin CLI version"))?;
    let body = json!({"metadata": {
        "apiKey": credentials.windsurf_api_key,
        "ideName": "devin",
        "ideVersion": version,
        "extensionVersion": version,
        "locale": "en"
    }});
    let (status, response) = post(&format!("{server}{STATUS}"), body)
        .await
        .map_err(Failure::Unavailable)?;
    match status {
        200 => parse_status(&response).ok_or(Failure::Unavailable("Invalid Devin status response")),
        401 | 403 => Err(Failure::SignedOut),
        _ => Err(Failure::Unavailable("Devin usage unavailable")),
    }
}

fn parse_status(response: &Value) -> Option<Reading> {
    let user = response.get("userStatus")?.as_object()?;
    let plan = user.get("planStatus").unwrap_or(&Value::Null);
    let plan_name = response
        .pointer("/planInfo/planName")
        .or_else(|| plan.pointer("/planInfo/planName"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let identity = user
        .get("email")
        .and_then(Value::as_str)
        .map(|email| Identity {
            email: email.to_owned(),
            plan: plan_name,
        });
    let windows = [("daily", "1d"), ("weekly", "7d")]
        .into_iter()
        .filter_map(|(key, label)| {
            let remaining = &plan[format!("{key}QuotaRemainingPercent")];
            let remaining = remaining
                .as_f64()
                .or_else(|| remaining.as_str()?.parse().ok())?;
            if !(0.0..=100.0).contains(&remaining) {
                return None;
            }
            let time = &plan[format!("{key}QuotaResetAtUnix")];
            let reset = time.as_i64().or_else(|| time.as_str()?.parse().ok());
            Some(UsageWindow {
                label: label.into(),
                used_pct: (100.0 - remaining) as f32,
                resets_at: reset
                    .filter(|time| *time > 0)
                    .and_then(|time| DateTime::from_timestamp(time, 0)),
            })
        })
        .collect();
    Some(Reading { identity, windows })
}

async fn post(url: &str, body: Value) -> Result<(u16, Value), &'static str> {
    let mut process = crate::process::command(if cfg!(windows) { "curl.exe" } else { "curl" })
        .args([
            "--disable",
            "--silent",
            "--proto",
            "=https",
            "--max-time",
            "20",
            "--max-filesize",
            "4194304",
            "--header",
            "Content-Type: application/json",
            "--header",
            "Connect-Protocol-Version: 1",
            "--data-binary",
            "@-",
            "--write-out",
            "\n%{http_code}",
            url,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| "Could not start curl for Devin")?;
    let mut stdin = process
        .stdin
        .take()
        .ok_or("Could not start Devin request")?;
    stdin
        .write_all(body.to_string().as_bytes())
        .await
        .map_err(|_| "Could not send Devin request")?;
    drop(stdin);
    let output = process
        .wait_with_output()
        .await
        .map_err(|_| "Could not read Devin response")?;
    if !output.status.success() {
        return Err("Could not reach Devin");
    }
    let split = output
        .stdout
        .iter()
        .rposition(|byte| *byte == b'\n')
        .ok_or("Invalid Devin response")?;
    let (data, status) = output.stdout.split_at(split);
    let status = &status[1..];
    let status: u16 = std::str::from_utf8(status)
        .ok()
        .and_then(|status| status.parse().ok())
        .ok_or("Invalid Devin response")?;
    let data = if status == 200 {
        serde_json::from_slice(data).map_err(|_| "Invalid Devin response")?
    } else {
        Value::Null
    };
    Ok((status, data))
}

pub(super) fn stored_key(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let credentials = toml::from_str::<Credentials>(&text).ok()?;
    (!credentials.windsurf_api_key.trim().is_empty()).then_some(credentials.windsurf_api_key)
}

pub(super) async fn save_token(directory: &Path, token: &str) -> Result<(), &'static str> {
    if token.is_empty() || token.contains(char::is_whitespace) {
        return Err("Paste the whole key or token on one line");
    }
    save(directory, credentials_for(token)).await
}

fn credentials_for(token: &str) -> Credentials {
    Credentials {
        windsurf_api_key: if token.starts_with("eyJ") {
            format!("devin-session-token${token}")
        } else {
            token.to_owned()
        },
        api_server_url: SERVER.to_owned(),
    }
}

async fn save(directory: &Path, credentials: Credentials) -> Result<(), &'static str> {
    request_status(&credentials)
        .await
        .map_err(|_| "Devin did not accept that login")?;
    let serialized =
        toml::to_string(&credentials).map_err(|_| "Could not encode the Devin profile")?;
    let mut file = tempfile::NamedTempFile::new_in(directory)
        .map_err(|_| "Could not create the Devin profile")?;
    file.write_all(serialized.as_bytes())
        .map_err(|_| "Could not write the Devin profile")?;
    file.persist(directory.join("credentials.toml"))
        .map_err(|_| "Could not save the Devin profile")?;
    Ok(())
}

pub(super) async fn login(directory: &Path, link: super::Link) -> Result<(), &'static str> {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|_| "Could not start Devin sign-in callback")?;
    let port = listener
        .local_addr()
        .map_err(|_| "Could not read Devin callback port")?
        .port();
    let redirect = format!("http://127.0.0.1:{port}/callback");
    let state = Uuid::new_v4().to_string();
    let verifier = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("redirect_uri", &redirect)
        .append_pair("state", &state)
        .append_pair("prompt", "select_account")
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .finish();
    let url = format!("{AUTHORIZE}?{query}");
    link(url.clone());
    let _ = open::that_detached(url);

    loop {
        let (mut stream, _) = listener
            .accept()
            .await
            .map_err(|_| "Devin callback was interrupted")?;
        match timeout(Duration::from_secs(2), callback(&mut stream, &state)).await {
            Ok(Callback::Code(code)) => {
                let result = finish_login(directory, code, verifier).await;
                if result.is_ok() {
                    respond(
                        &mut stream,
                        "200 OK",
                        "Devin connected. Return to Hyperlattice.",
                    )
                    .await;
                } else {
                    respond(
                        &mut stream,
                        "400 Bad Request",
                        "Devin sign-in failed. Return to Hyperlattice.",
                    )
                    .await;
                }
                return result;
            }
            Ok(Callback::Declined) => {
                respond(
                    &mut stream,
                    "400 Bad Request",
                    "Devin sign-in was declined.",
                )
                .await;
                return Err("Devin sign-in was declined");
            }
            _ => {
                respond(
                    &mut stream,
                    "400 Bad Request",
                    "Invalid Devin sign-in callback.",
                )
                .await
            }
        }
    }
}

enum Callback {
    Code(String),
    Declined,
    Invalid,
}

async fn callback(stream: &mut TcpStream, state: &str) -> Callback {
    let mut line = String::new();
    if BufReader::new(stream.take(4096))
        .read_line(&mut line)
        .await
        .is_err()
        || !line.ends_with('\n')
    {
        return Callback::Invalid;
    }
    let Some(query) = line
        .strip_prefix("GET /callback?")
        .and_then(|request| request.split_whitespace().next())
    else {
        return Callback::Invalid;
    };
    let fields: Vec<_> = form_urlencoded::parse(query.as_bytes()).collect();
    let field = |name| {
        fields
            .iter()
            .find_map(|(key, value)| (key == name).then_some(value.as_ref()))
    };
    if field("state") != Some(state) {
        return Callback::Invalid;
    }
    match field("code").filter(|code| !code.is_empty()) {
        Some(code) => Callback::Code(code.to_owned()),
        None if field("error").is_some() => Callback::Declined,
        None => Callback::Invalid,
    }
}

async fn respond(stream: &mut TcpStream, status: &str, text: &str) {
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
    let _ = timeout(Duration::from_secs(2), stream.write_all(reply.as_bytes())).await;
}

async fn finish_login(
    directory: &Path,
    code: String,
    verifier: String,
) -> Result<(), &'static str> {
    let (status, response) =
        post(TOKEN_URL, json!({"code": code, "code_verifier": verifier})).await?;
    let token = response["token"]
        .as_str()
        .filter(|token| !token.is_empty())
        .filter(|_| status == 200)
        .ok_or("Devin did not return a login token")?;
    save(directory, credentials_for(token)).await
}

struct AcpSwapGuard {
    cli: PathBuf,
    backup: PathBuf,
    target: PathBuf,
    committed: bool,
}

impl AcpSwapGuard {
    fn prepare(target: PathBuf) -> Result<Self, &'static str> {
        let cli = default_credentials().map_err(|_| "Could not find the Devin CLI profile")?;
        let backup = cli.with_file_name("credentials.hyperlattice-backup.toml");
        if backup.exists() {
            return Err("An earlier Devin sign-in did not finish. Check your Devin profile folder");
        }
        if cli.exists() {
            std::fs::rename(&cli, &backup)
                .map_err(|_| "Could not set your Devin CLI login aside")?;
        }
        Ok(Self {
            cli,
            backup,
            target,
            committed: false,
        })
    }

    fn finish(mut self) -> Result<(), &'static str> {
        let moved = if self.cli.exists() {
            std::fs::copy(&self.cli, self.target.join("credentials.toml"))
                .and_then(|_| std::fs::remove_file(&self.cli))
                .map_err(|_| "Could not save the new Devin login")
        } else {
            Err("Devin ACP did not save a login")
        };
        if self.backup.exists() {
            std::fs::rename(&self.backup, &self.cli)
                .map_err(|_| "Could not restore your Devin CLI login")?;
        }
        self.committed = true;
        moved
    }
}

impl Drop for AcpSwapGuard {
    fn drop(&mut self) {
        if !self.committed {
            let _ = std::fs::remove_file(&self.cli);
            if self.backup.exists() {
                let _ = std::fs::rename(&self.backup, &self.cli);
            }
        }
    }
}

pub(super) async fn acp_login(target: Option<PathBuf>) -> Result<(), &'static str> {
    let guard = match target {
        Some(dir) => Some(AcpSwapGuard::prepare(dir)?),
        None => None,
    };
    let spawn = |program: &str| {
        let mut command = crate::process::command(program);
        command
            .args(["acp", "--process-model", "in-process"])
            .env_remove("WINDSURF_API_KEY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        command.spawn()
    };
    let mut child = match spawn("devin") {
        #[cfg(windows)]
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => match spawn("devin.exe") {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => spawn("devin.cmd"),
            result => result,
        },
        result => result,
    }
    .map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => "Devin CLI not found",
        _ => "Could not start Devin ACP",
    })?;
    let stdin = child.stdin.take().ok_or("Could not open Devin ACP input")?;
    let stdout = child
        .stdout
        .take()
        .ok_or("Could not open Devin ACP output")?;
    acp_authenticate(stdout, stdin).await?;
    drop(child);
    match guard {
        Some(guard) => guard.finish(),
        None => Ok(()),
    }
}

async fn acp_authenticate<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    reader: R,
    mut writer: W,
) -> Result<(), &'static str> {
    let mut lines = BufReader::new(reader).lines();
    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientCapabilities": {},
            "clientInfo": {
                "name": "hyperlattice",
                "version": env!("CARGO_PKG_VERSION")
            }
        }
    });
    writer
        .write_all(format!("{init}\n").as_bytes())
        .await
        .map_err(|_| "Could not talk to Devin ACP")?;
    writer
        .flush()
        .await
        .map_err(|_| "Could not talk to Devin ACP")?;

    let init_result = loop {
        let line = lines
            .next_line()
            .await
            .map_err(|_| "Could not read Devin ACP response")?
            .ok_or("Devin ACP closed before initialize")?;
        let Ok(message) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if message["id"].as_u64() == Some(1) && message.get("method").is_none() {
            if message.get("error").is_some() {
                return Err("Devin ACP initialize failed");
            }
            break message.get("result").cloned().unwrap_or(Value::Null);
        }
    };

    let method_id = init_result["authMethods"]
        .as_array()
        .and_then(|methods| {
            methods
                .iter()
                .find(|m| m["id"].as_str() == Some("devin-browser"))
                .or_else(|| methods.first())
                .and_then(|m| m["id"].as_str())
        })
        .unwrap_or("devin-browser");

    let auth = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "authenticate",
        "params": { "methodId": method_id }
    });
    writer
        .write_all(format!("{auth}\n").as_bytes())
        .await
        .map_err(|_| "Could not start Devin ACP authentication")?;
    writer
        .flush()
        .await
        .map_err(|_| "Could not start Devin ACP authentication")?;

    loop {
        let line = lines
            .next_line()
            .await
            .map_err(|_| "Could not read Devin ACP authentication result")?
            .ok_or("Devin ACP closed during sign-in")?;
        let Ok(message) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if message["id"].as_u64() == Some(2) && message.get("method").is_none() {
            if message.get("error").is_some() {
                return Err("Devin ACP sign-in failed");
            }
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_usage_only_from_known_devin_servers() {
        assert_eq!(
            known_server("https://server.self-serve.windsurf.com/"),
            Some("https://server.self-serve.windsurf.com")
        );
        assert_eq!(known_server(SERVER), Some(SERVER));
        assert_eq!(known_server("https://example.com"), None);
    }

    #[test]
    fn normalizes_devin_remaining_percent_and_protobuf_timestamp_strings() {
        let response = json!({"userStatus": {"planStatus": {
            "dailyQuotaRemainingPercent": 83,
            "dailyQuotaResetAtUnix": "1800000000",
            "weeklyQuotaRemainingPercent": 42
        }}});
        let windows = parse_status(&response).unwrap().windows;
        assert_eq!(windows[0].label, "1d");
        assert_eq!(windows[0].used_pct, 17.0);
        assert_eq!(windows[0].resets_at.unwrap().timestamp(), 1800000000);
        assert_eq!(windows[1].used_pct, 58.0);
    }

    #[tokio::test]
    async fn accepts_only_the_matching_browser_callback() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        for (state, expected) in [("wrong-state", false), ("our-state", true)] {
            let mut client = TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap();
            let (mut server, _) = listener.accept().await.unwrap();
            client
                .write_all(
                    format!("GET /callback?code=one%2Btwo&state={state} HTTP/1.1\r\n\r\n")
                        .as_bytes(),
                )
                .await
                .unwrap();
            match callback(&mut server, "our-state").await {
                Callback::Code(code) if expected => assert_eq!(code, "one+two"),
                Callback::Invalid if !expected => {}
                _ => panic!("callback did not match the requested state"),
            }
        }
    }

    #[tokio::test]
    async fn acp_authenticate_discovers_browser_method_and_handles_errors() {
        let (client_io, server_io) = tokio::io::duplex(4096);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);
        let server = tokio::spawn(async move {
            let mut lines = BufReader::new(server_read).lines();
            let init: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(init["method"], "initialize");
            server_write
                .write_all(
                    format!(
                        "{}\n",
                        json!({
                            "jsonrpc": "2.0",
                            "id": 1,
                            "result": {
                                "protocolVersion": 1,
                                "authMethods": [{"id": "devin-browser", "name": "Log in with browser"}]
                            }
                        })
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            let auth: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(auth["method"], "authenticate");
            assert_eq!(auth["params"]["methodId"], "devin-browser");
            server_write
                .write_all(
                    format!("{}\n", json!({"jsonrpc": "2.0", "id": 2, "result": {}})).as_bytes(),
                )
                .await
                .unwrap();
        });
        acp_authenticate(client_read, client_write).await.unwrap();
        server.await.unwrap();

        let (client_io, server_io) = tokio::io::duplex(4096);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);
        let server = tokio::spawn(async move {
            let mut lines = BufReader::new(server_read).lines();
            let _ = lines.next_line().await.unwrap();
            server_write
                .write_all(
                    format!(
                        "{}\n",
                        json!({"jsonrpc": "2.0", "id": 1, "result": {"protocolVersion": 1}})
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            let _ = lines.next_line().await.unwrap();
            server_write
                .write_all(
                    format!(
                        "{}\n",
                        json!({"jsonrpc": "2.0", "id": 2, "error": {"code": -1, "message": "cancelled"}})
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });
        assert!(acp_authenticate(client_read, client_write).await.is_err());
        server.await.unwrap();
    }
}

//! Runs the server behind the app: it starts agents, keeps their threads and serves the
//! interface. It only listens on the loopback interface.

use crate::client::{has_ended, reach};
use crate::log::note;
use crate::server::{Home, write_private};
use chrono::{DateTime, Days, Utc};
use serde_json::Value;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tokio::time::Instant;

/// The first start creates the database.
const START_TIMEOUT: Duration = Duration::from_secs(90);
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const STOP_TIMEOUT: Duration = Duration::from_secs(8);
/// A window whose sign-in ends sooner signs in again when it opens, so that it does not end while
/// someone works.
const SIGNED_IN: Days = Days::new(7);
const PORT: u16 = 47420;
/// Would tie this server to the T3 Code, or the agent session, that the app was opened from.
const FOREIGN: &[&str] = &[
    "T3CODE_",
    "HYPERLATTICE_APP_",
    "VITE_DEV_SERVER_URL",
    "AI_AGENT",
    "CLAUDECODE",
    "CLAUDE_AGENT_SDK_VERSION",
    "CLAUDE_CODE_CHILD_",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_MESSAGING_",
    "CLAUDE_CODE_SESSION_",
    "CLAUDE_CODE_STARTER_",
    "CLAUDE_CODE_TASK_LIST_ID",
    "CLAUDE_EFFORT",
    "CLAUDE_PID",
];

pub(crate) struct Workspace {
    folder: PathBuf,
    log: PathBuf,
    port: PathBuf,
    running: Mutex<Option<Running>>,
}

struct Running {
    /// `None` if an earlier daemon started it.
    child: Option<Child>,
    port: u16,
}

/// Who a one-time address is for.
pub(crate) struct Visitor<'a> {
    pub label: &'a str,
    /// Names the sessions made with it, so that they can be ended together.
    pub subject: &'a str,
    /// Empty for everything that the owner of this machine may do.
    pub scopes: &'a [&'a str],
}

/// Where the server keeps its data, and reads what guests may use.
pub(crate) fn folder(home: &Home) -> PathBuf {
    home.data.join("workspace")
}

/// The IDs of the agents' sessions that the server in this folder runs. Empty if a newer server
/// keeps them in another way.
pub(crate) fn sessions(folder: &Path) -> Vec<String> {
    let read = || {
        let database = rusqlite::Connection::open_with_flags(
            folder.join("userdata").join("statev2.sqlite"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        database.busy_timeout(Duration::from_millis(200))?;
        let mut query = database.prepare(
            "SELECT json_extract(payload_json, '$.nativeThreadRef.nativeId')
             FROM orchestration_v2_projection_provider_threads",
        )?;
        let ids = query.query_map([], |row| row.get::<_, Option<String>>(0))?;
        ids.filter_map(Result::transpose).collect()
    };
    let ids: rusqlite::Result<_> = read();
    ids.unwrap_or_default()
}

impl Workspace {
    pub fn new(home: &Home) -> Self {
        Self {
            folder: folder(home),
            log: home.folder().join("workspace.log"),
            port: home.folder().join("workspace-port"),
            running: Mutex::default(),
        }
    }

    /// Where the server listens. Starts it if it isn't running.
    pub async fn port(&self) -> Result<u16, String> {
        let mut running = self.running.lock().await;
        if let Some(server) = running.as_mut() {
            let alive = match server.child.as_mut() {
                Some(child) => matches!(child.try_wait(), Ok(None)),
                None => answers(server.port).await,
            };
            if alive {
                return Ok(server.port);
            }
        }
        *running = None;
        let saved = std::fs::read_to_string(&self.port)
            .ok()
            .and_then(|port| port.trim().parse().ok())
            .unwrap_or(PORT);
        // A daemon that crashed leaves its server behind, with everyone's agents.
        let left = |(process, port)| port == saved && !has_ended(process);
        if self.owner().is_some_and(left) && answers(saved).await {
            *running = Some(Running {
                child: None,
                port: saved,
            });
            return Ok(saved);
        }
        let port = free(saved)?;
        let server = self.start(port).await?;
        // The interface keeps its settings by address, so the port should stay the same.
        write_private(&self.port, port.to_string().as_bytes())
            .map_err(|error| format!("{}: {error}", self.port.display()))?;
        *running = Some(server);
        Ok(port)
    }

    /// The interface's address, for a window that is still signed in with one of these cookies.
    /// To sign in again, the server's own program has to start once more.
    pub async fn resume(&self, cookies: &str) -> Result<Option<String>, String> {
        let port = self.port().await?;
        Ok(knows(port, cookies)
            .await
            .then(|| format!("http://127.0.0.1:{port}/")))
    }

    /// Starts the server again if it crashed.
    pub async fn revive(&self) {
        // While someone has the lock, it is starting.
        if self.running.try_lock().is_ok()
            && let Err(error) = self.port().await
        {
            note(error);
        }
    }

    /// The process and port the server wrote down.
    fn owner(&self) -> Option<(u32, u16)> {
        let file = self.folder.join("userdata").join("server-runtime.json");
        let state: Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
        Some((
            state["pid"].as_u64()?.try_into().ok()?,
            state["port"].as_u64()?.try_into().ok()?,
        ))
    }

    async fn start(&self, port: u16) -> Result<Running, String> {
        let file = |error: std::io::Error| format!("{}: {error}", self.folder.display());
        crate::server::create_private_folder(&self.folder).map_err(file)?;
        let log = std::fs::File::create(&self.log)
            .map_err(|error| format!("{}: {error}", self.log.display()))?;
        let errors = log.try_clone().map_err(|error| error.to_string())?;
        let port_text = port.to_string();
        let mut child = self
            .program()?
            .args(["serve", "--no-browser", "--host", "127.0.0.1", "--port"])
            .arg(&port_text)
            .stdin(Stdio::null())
            .stdout(log)
            .stderr(errors)
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| format!("Node.js did not start: {error}"))?;
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            if answers(port).await {
                note(format!("the app's server listens on port {port}"));
                return Ok(Running {
                    child: Some(child),
                    port,
                });
            }
            let ended = child.try_wait().map_err(|error| error.to_string())?;
            if ended.is_some() || Instant::now() > deadline {
                let why = if ended.is_some() {
                    "stopped while it started"
                } else {
                    "did not start in time"
                };
                let text = std::fs::read_to_string(&self.log).unwrap_or_default();
                let last: Vec<_> = text.lines().rev().take(6).collect();
                return Err(format!(
                    "The app's server {why}.\n{}\nSee {}",
                    last.into_iter().rev().collect::<Vec<_>>().join("\n"),
                    self.log.display()
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn program(&self) -> Result<Command, String> {
        let mut command = hl_engine::process::command(node()?);
        command.arg(server()?);
        for (name, _) in std::env::vars_os() {
            let text = name.to_string_lossy();
            if FOREIGN.iter().any(|prefix| text.starts_with(prefix)) {
                command.env_remove(&name);
            }
        }
        command
            .env("HYPERLATTICE_APP_HOME", &self.folder)
            .env("HYPERLATTICE_APP_TELEMETRY_ENABLED", "false")
            .env("NODE_NO_WARNINGS", "1");
        if let Some(folder) = hl_engine::home_dir() {
            command.current_dir(folder);
        }
        Ok(command)
    }

    /// Runs one of the server's own commands in this terminal.
    pub async fn command(&self, arguments: &[OsString]) -> Result<ExitStatus, String> {
        let mut command = self.program()?;
        if let Ok(folder) = std::env::current_dir() {
            command.current_dir(folder);
        }
        command
            .args(arguments)
            .status()
            .await
            .map_err(|error| format!("Node.js did not start: {error}"))
    }

    async fn ask(&self, arguments: &[&str]) -> Result<String, String> {
        let output = self
            .program()?
            .args(arguments)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|error| format!("Node.js did not start: {error}"))?;
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
        }
        note(format!(
            "the app's server refused: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
        Err("The app's server could not change who has access.".into())
    }

    /// A code that signs someone in once.
    pub async fn admit(&self, visitor: Visitor<'_>) -> Result<String, String> {
        let mut arguments = vec!["auth", "pairing", "create", "--json", "--ttl", "10m"];
        arguments.extend(["--label", visitor.label, "--subject", visitor.subject]);
        for scope in visitor.scopes {
            arguments.extend(["--scope", scope]);
        }
        let reply: Value = serde_json::from_str(&self.ask(&arguments).await?)
            .map_err(|error| format!("The app's server gave an unknown answer: {error}"))?;
        reply["credential"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| "The app's server gave no code.".into())
    }

    /// Ends all sessions that were made for `subject`.
    pub async fn dismiss(&self, subject: &str) -> Result<(), String> {
        let list: Value =
            serde_json::from_str(&self.ask(&["auth", "session", "list", "--json"]).await?)
                .map_err(|error| format!("The app's server gave an unknown answer: {error}"))?;
        for session in list.as_array().into_iter().flatten() {
            if session["subject"] == subject
                && let Some(id) = session["sessionId"].as_str()
            {
                self.ask(&["auth", "session", "revoke", id]).await?;
            }
        }
        Ok(())
    }

    pub async fn stop(&self) {
        let Some(server) = self.running.lock().await.take() else {
            return;
        };
        let id = match &server.child {
            Some(child) => child.id(),
            None => self.owner().map(|(id, _)| id),
        };
        if let Some(id) = id {
            // Its agents and terminals must end too. Windows would leave them running.
            let (program, arguments): (_, &[&str]) = if cfg!(windows) {
                ("taskkill", &["/T", "/F", "/PID"])
            } else {
                ("kill", &["-TERM"])
            };
            let _ = hl_engine::process::command(program)
                .args(arguments)
                .arg(id.to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
        }
        if let Some(mut child) = server.child
            && tokio::time::timeout(STOP_TIMEOUT, child.wait())
                .await
                .is_err()
        {
            let _ = child.kill().await;
        }
    }
}

/// Whether the app's server answers on `port`. It refuses requests while it starts.
pub(crate) async fn answers(port: u16) -> bool {
    ask(port, "/.well-known/t3/environment", "")
        .await
        .is_some_and(|reply| reply.contains("\"environmentId\""))
}

/// Whether the server knows one of these cookies for a while longer, so that nobody has to sign
/// in again.
async fn knows(port: u16, cookies: &str) -> bool {
    if cookies.is_empty() || cookies.contains(|c: char| c.is_control()) {
        return false;
    }
    let cookies = format!("Cookie: {cookies}\r\n");
    let Some(reply) = ask(port, "/api/auth/session", &cookies).await else {
        return false;
    };
    let ends = reply
        .split_once("\"expiresAt\":\"")
        .and_then(|(_, rest)| rest.split('"').next()?.parse::<DateTime<Utc>>().ok());
    reply.contains("\"authenticated\":true")
        && ends.is_some_and(|ends| ends > Utc::now() + SIGNED_IN)
}

/// Asks a server on this computer for a page. Replies with its headers too.
async fn ask(port: u16, path: &str, headers: &str) -> Option<String> {
    let ask = async {
        let mut stream = reach(([127, 0, 0, 1], port).into()).await?;
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{headers}Connection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await?;
        let mut reply = Vec::new();
        stream.take(64 * 1024).read_to_end(&mut reply).await?;
        std::io::Result::Ok(reply)
    };
    let reply = tokio::time::timeout(PROBE_TIMEOUT, ask).await.ok()?.ok()?;
    let reply = String::from_utf8_lossy(&reply).into_owned();
    reply.starts_with("HTTP/1.1 200").then_some(reply)
}

/// `wanted`, unless another program has it.
pub(crate) fn free(wanted: u16) -> Result<u16, String> {
    let bind = |port| std::net::TcpListener::bind(("127.0.0.1", port));
    bind(wanted)
        .or_else(|_| bind(0))
        .and_then(|listener| listener.local_addr())
        .map(|address| address.port())
        .map_err(|error| format!("There is no free port: {error}"))
}

/// The server's program: beside this one when installed, or as built in the source tree.
fn server() -> Result<PathBuf, String> {
    const PROGRAM: &str = "dist/bin.mjs";
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui/apps/server");
    std::env::var_os("HYPERLATTICE_SERVER")
        .map(PathBuf::from)
        .into_iter()
        .chain(beside("server"))
        .chain([source])
        .map(|folder| folder.join(PROGRAM))
        .find(|program| program.is_file())
        .ok_or_else(|| "Hyperlattice's server isn't built yet. In the ui folder, install its packages and run its build. README.md has the commands.".into())
}

fn node() -> Result<PathBuf, String> {
    let name = if cfg!(windows) { "node.exe" } else { "node" };
    let path = hl_engine::process::path_with_user_bins()
        .or_else(|| std::env::var_os("PATH"))
        .unwrap_or_default();
    beside("server")
        .into_iter()
        .chain(std::env::split_paths(&path))
        .map(|folder| folder.join(name))
        .find(|program| program.is_file())
        .ok_or_else(|| "Hyperlattice needs Node.js 24.10 or newer. Get it at nodejs.org.".into())
}

fn beside(name: &str) -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    let folder = executable.parent()?;
    #[cfg(target_os = "macos")]
    if folder.ends_with("Contents/MacOS") {
        return Some(folder.parent()?.join("Resources").join(name));
    }
    Some(folder.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn lists_the_sessions_of_its_server() {
        let dir = tempfile::tempdir().unwrap();
        assert!(sessions(dir.path()).is_empty());
        std::fs::create_dir(dir.path().join("userdata")).unwrap();
        let database =
            rusqlite::Connection::open(dir.path().join("userdata/statev2.sqlite")).unwrap();
        database
            .execute_batch(
                r#"CREATE TABLE orchestration_v2_projection_provider_threads (payload_json TEXT);
                INSERT INTO orchestration_v2_projection_provider_threads VALUES
                ('{"nativeThreadRef":{"nativeId":"a"}}'), ('{"nativeThreadRef":null}');"#,
            )
            .unwrap();
        assert_eq!(sessions(dir.path()), ["a"]);
    }

    #[tokio::test]
    async fn says_at_once_that_nobody_listens() {
        let port = free(0).unwrap();
        let start = Instant::now();
        assert!(!answers(port).await);
        // Windows itself takes two seconds.
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn asks_the_server_whether_it_knows_a_window() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = vec![0; 1024];
                let length = stream.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request[..length]).into_owned();
                let known = |cookie| request.contains(&format!("\r\nCookie: s={cookie}\r\n"));
                let session = |days| {
                    let ends = Utc::now() + Days::new(days);
                    let ends = ends.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                    format!(r#"{{"authenticated":true,"expiresAt":"{ends}"}}"#)
                };
                let state = if known("good") {
                    session(8)
                } else if known("ending") {
                    session(6)
                } else {
                    r#"{"authenticated":false}"#.into()
                };
                let reply = format!("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{state}");
                stream.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        assert!(knows(port, "s=good").await);
        for cookies in ["", "s=old", "s=ending", "s=good\r\nX: y"] {
            assert!(!knows(port, cookies).await, "{cookies:?}");
        }
    }
}

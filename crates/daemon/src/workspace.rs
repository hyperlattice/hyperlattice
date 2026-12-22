//! Runs the server behind the app: it starts agents, keeps their threads and serves the
//! interface. It only listens on the loopback interface.

use crate::log::note;
use crate::server::{Home, write_private};
use serde_json::Value;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tokio::time::Instant;

/// The first start creates the database.
const START_TIMEOUT: Duration = Duration::from_secs(90);
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const STOP_TIMEOUT: Duration = Duration::from_secs(8);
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
        if self.owner().is_some_and(|(_, port)| port == saved) && answers(saved).await {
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
            tokio::time::sleep(Duration::from_millis(150)).await;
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

    /// The projects that guests see. The server reads this for every request.
    pub fn shared(&self) -> Vec<String> {
        std::fs::read(self.folder.join("shared-projects.json"))
            .ok()
            .and_then(|text| serde_json::from_slice(&text).ok())
            .unwrap_or_default()
    }

    pub fn share(&self, projects: &[String]) -> Result<(), String> {
        let file = self.folder.join("shared-projects.json");
        write_private(&file, &serde_json::to_vec(projects).unwrap_or_default())
            .map_err(|error| format!("{}: {error}", file.display()))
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
async fn answers(port: u16) -> bool {
    let ask = async {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await?;
        let request = "GET /.well-known/t3/environment HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
        stream.write_all(request.as_bytes()).await?;
        let mut reply = Vec::new();
        stream.take(64 * 1024).read_to_end(&mut reply).await?;
        std::io::Result::Ok(reply)
    };
    match tokio::time::timeout(PROBE_TIMEOUT, ask).await {
        Ok(Ok(reply)) => {
            reply.starts_with(b"HTTP/1.1 200")
                && reply
                    .windows(b"\"environmentId\"".len())
                    .any(|part| part == b"\"environmentId\"")
        }
        _ => false,
    }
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
        .ok_or_else(|| "A part of Hyperlattice is missing: its server. Install it again.".into())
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
    Some(std::env::current_exe().ok()?.parent()?.join(name))
}

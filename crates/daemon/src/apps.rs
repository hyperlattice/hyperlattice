//! Other apps that open inside this one, with their own threads, sign-ins and subscriptions.
//!
//! Most are web pages. Orca and T3 Code run on this computer: their own programs serve their
//! interface here and say how to sign in, so nothing reads or copies their data.

use crate::log::note;
use crate::protocol::{App, Apps as View};
use crate::server::{Home, create_private_folder, write_private};
use crate::workspace::answers;
use hl_engine::process;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tokio::time::timeout;

const START: Duration = Duration::from_secs(90);
const PATIENCE: Duration = Duration::from_secs(20);
const MAX_APPS: usize = 50;
/// `orca serve` ends with this when Orca already runs.
const IN_USE: i32 = 3;
/// Would tie an app to the one that this was started from.
const FOREIGN: &[&str] = &[
    "T3CODE_",
    "HYPERLATTICE_APP_",
    "ELECTRON_",
    "ORCA_PANE_",
    "ORCA_TERMINAL_",
    "AI_AGENT",
    "CLAUDECODE",
    "CLAUDE_CODE_",
];

enum Source {
    Page(&'static str),
    Orca,
    T3,
}

/// The apps on offer: ID, name and where they are.
const KNOWN: &[(&str, &str, Source)] = &[
    ("orca", "Orca", Source::Orca),
    ("t3code", "T3 Code", Source::T3),
    ("claude", "Claude", Source::Page("https://claude.ai/")),
    ("chatgpt", "ChatGPT", Source::Page("https://chatgpt.com/")),
    ("codex", "Codex", Source::Page("https://chatgpt.com/codex")),
    (
        "cursor",
        "Cursor",
        Source::Page("https://cursor.com/agents"),
    ),
    ("devin", "Devin", Source::Page("https://app.devin.ai/")),
    (
        "copilot",
        "Copilot",
        Source::Page("https://github.com/copilot"),
    ),
    (
        "gemini",
        "Gemini",
        Source::Page("https://gemini.google.com/"),
    ),
];

/// One that this user keeps in the sidebar.
#[derive(Clone, Serialize, Deserialize)]
struct Saved {
    id: String,
    name: String,
    /// Only for an address of the user's own.
    #[serde(default)]
    url: Option<String>,
}

/// The Orca that was started here. It is written down, because it outlives a crash of the daemon.
#[derive(Clone, Default, Serialize, Deserialize)]
struct Served {
    address: String,
    /// What Orca calls our access to it.
    device: String,
    process: Option<u32>,
}

pub(crate) struct Apps {
    list: PathBuf,
    served: PathBuf,
    changing: std::sync::Mutex<()>,
    orca: Mutex<Option<Child>>,
}

fn read<T: serde::de::DeserializeOwned + Default>(file: &Path) -> T {
    std::fs::read(file)
        .ok()
        .and_then(|text| serde_json::from_slice(&text).ok())
        .unwrap_or_default()
}

fn write(file: &Path, content: &impl Serialize) -> Result<(), String> {
    file.parent()
        .map_or(Ok(()), create_private_folder)
        .and_then(|()| write_private(file, &serde_json::to_vec(content).unwrap_or_default()))
        .map_err(|error| format!("{}: {error}", file.display()))
}

fn known(id: &str) -> Option<&'static (&'static str, &'static str, Source)> {
    KNOWN.iter().find(|(known, ..)| *known == id)
}

/// The part of an address that says whose page it is.
fn site(address: &str) -> Option<String> {
    let url = Url::parse(address).ok()?;
    let host = url.host_str()?;
    let host = host.strip_prefix("www.").unwrap_or(host);
    Some(
        url.port()
            .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}")),
    )
}

fn shown(app: &Saved) -> App {
    let source = known(&app.id).map(|(.., source)| source);
    let installed = match source {
        Some(Source::Orca) => orca().is_some(),
        Some(Source::T3) => t3().is_some(),
        Some(Source::Page(_)) | None => true,
    };
    App {
        id: app.id.clone(),
        name: app.name.clone(),
        site: match source {
            Some(Source::Page(url)) => site(url),
            Some(Source::Orca | Source::T3) => None,
            None => app.url.as_deref().and_then(site),
        },
        installed,
        // T3 Code has none: this app sends nobody to its makers.
        get: match source {
            Some(Source::Orca) if !installed => Some("https://orca.dev/download".into()),
            _ => None,
        },
        serves: matches!(source, Some(Source::Orca)),
    }
}

/// One of the apps on offer, as it is kept.
fn offered((id, name, _): &(&str, &str, Source)) -> Saved {
    Saved {
        id: (*id).into(),
        name: (*name).into(),
        url: None,
    }
}

/// A web address as someone types it.
fn address(text: &str) -> Result<Url, String> {
    let text = text.trim();
    let given = if text.contains("://") {
        text.to_owned()
    } else {
        let host = text.split(['/', ':']).next().unwrap_or_default();
        let here = host == "localhost" || host.parse::<std::net::Ipv4Addr>().is_ok();
        format!("{}://{text}", if here { "http" } else { "https" })
    };
    Url::parse(&given)
        .ok()
        .filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && url
                    .host_str()
                    .is_some_and(|host| host == "localhost" || host.contains(['.', ':']))
                && url.username().is_empty()
                && url.password().is_none()
        })
        .ok_or_else(|| "This is not a web address.".into())
}

impl Apps {
    pub fn new(home: &Home) -> Self {
        Self {
            list: home.folder().join("apps.json"),
            served: home.folder().join("orca.json"),
            changing: std::sync::Mutex::default(),
            orca: Mutex::default(),
        }
    }

    pub fn view(&self) -> View {
        let saved: Vec<Saved> = read(&self.list);
        View {
            more: KNOWN
                .iter()
                .filter(|(id, ..)| saved.iter().all(|app| app.id != *id))
                .map(|known| shown(&offered(known)))
                // The user could do nothing with the others.
                .filter(|app| app.installed || app.get.is_some())
                .collect(),
            mine: saved.iter().map(shown).collect(),
        }
    }

    fn change<T>(
        &self,
        change: impl FnOnce(&mut Vec<Saved>) -> Result<T, String>,
    ) -> Result<T, String> {
        let _one = self
            .changing
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut saved = read(&self.list);
        let result = change(&mut saved)?;
        write(&self.list, &saved)?;
        Ok(result)
    }

    /// Keeps an app, given its ID or a web address. Returns its ID.
    pub fn add(&self, app: &str) -> Result<String, String> {
        let new = if let Some(known) = known(app) {
            offered(known)
        } else {
            let url: String = address(app)?.into();
            let same = |(.., source): &&(_, _, Source)| matches!(source, Source::Page(page) if *page == url);
            // With an entry of its own, it would ask for a second sign-in.
            KNOWN.iter().find(same).map_or_else(
                || Saved {
                    id: format!("web-{}", uuid::Uuid::new_v4().simple()),
                    name: site(&url).unwrap_or_default(),
                    url: Some(url.clone()),
                },
                offered,
            )
        };
        self.change(|saved| {
            let same = |old: &&Saved| old.id == new.id || (new.url.is_some() && old.url == new.url);
            if let Some(old) = saved.iter().find(same) {
                return Ok(old.id.clone());
            }
            if saved.len() >= MAX_APPS {
                return Err("Remove an app first.".into());
            }
            saved.push(new.clone());
            Ok(new.id)
        })
    }

    pub async fn remove(&self, id: &str) -> Result<(), String> {
        self.quit(id).await;
        self.change(|saved| {
            saved.retain(|app| app.id != id);
            Ok(())
        })
    }

    /// The address that opens an app. It may sign in, so it must not be shown or kept.
    pub async fn open(&self, id: &str) -> Result<String, String> {
        match known(id).map(|(.., source)| source) {
            Some(Source::Page(url)) => Ok((*url).to_owned()),
            Some(Source::Orca) => self.open_orca().await,
            Some(Source::T3) => open_t3().await,
            None => read::<Vec<Saved>>(&self.list)
                .into_iter()
                .find(|app| app.id == id)
                .and_then(|app| app.url)
                .ok_or_else(|| "This app is gone.".into()),
        }
    }

    /// Ends what was started for an app. Its threads stay where it keeps them.
    pub async fn quit(&self, id: &str) {
        if id == "orca" {
            let mut running = self.orca.lock().await;
            self.stop_orca(&mut running).await;
        }
    }

    pub async fn stop(&self) {
        self.quit("orca").await;
    }

    async fn stop_orca(&self, running: &mut Option<Child>) {
        let served: Served = read(&self.served);
        let process = running.as_ref().map_or(served.process, Child::id);
        // Without a child, the number may be another program's by now.
        let ours = running.is_some() || is_orca(&served.address).await;
        if let Some(process) = process.filter(|_| ours) {
            end(process).await;
        }
        if let Some(mut child) = running.take()
            && timeout(PATIENCE, child.wait()).await.is_err()
        {
            let _ = child.kill().await;
        }
        let kept = Served {
            device: served.device,
            ..Served::default()
        };
        let _ = write(&self.served, &kept);
    }

    /// Orca allows one server for its threads, so this one stays until the app is closed.
    async fn open_orca(&self) -> Result<String, String> {
        let program = orca().ok_or("Orca isn't installed.")?;
        let mut running = self.orca.lock().await;
        let before: Served = read(&self.served);
        if is_orca(&before.address).await {
            return Ok(before.address);
        }
        if running.is_some() {
            self.stop_orca(&mut running).await;
        }
        // Loopback only: Orca would otherwise listen on the whole network.
        let mut child = app_command(&program)
            .args(["serve", "--bind", "127.0.0.1"])
            .args([
                "--pairing-address",
                "127.0.0.1",
                "--refuse-public",
                "--json",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("Orca did not start: {error}"))?;
        let (Some(out), Some(errors)) = (child.stdout.take(), child.stderr.take()) else {
            return Err("Orca did not start.".into());
        };
        let said = tokio::spawn(last_words(errors));
        let mut lines = BufReader::new(out).lines();
        let ready = async {
            while let Ok(Some(line)) = lines.next_line().await {
                if let Ok(ready) = serde_json::from_str::<Value>(&line)
                    && ready["type"] == "orca_server_ready"
                {
                    return Some(ready);
                }
            }
            None
        };
        let Some(ready) = timeout(START, ready).await.ok().flatten() else {
            let code = match timeout(Duration::from_secs(2), child.wait()).await {
                Ok(Ok(status)) => status.code(),
                _ => None,
            };
            if code == Some(IN_USE) {
                return Err("Orca is already open. Quit it, then try again.".into());
            }
            if let Some(process) = child.id() {
                end(process).await;
            }
            let _ = child.kill().await;
            let why = timeout(Duration::from_secs(1), said).await;
            let why = why.ok().and_then(Result::ok).unwrap_or_default();
            return Err(format!("Orca did not start. {why}").trim_end().into());
        };
        // A full pipe would stop it.
        tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
        let pairing = &ready["pairing"];
        let served = Served {
            address: pairing["webClientUrl"].as_str().unwrap_or_default().into(),
            device: pairing["deviceId"].as_str().unwrap_or_default().into(),
            process: child.id(),
        };
        *running = Some(child);
        if local(&served.address).is_none() {
            self.stop_orca(&mut running).await;
            return Err("This Orca can't be opened here. Update it first.".into());
        }
        write(&self.served, &served)?;
        note("started Orca");
        if !before.device.is_empty() && before.device != served.device {
            // Otherwise Orca would list one more device after every start.
            tokio::spawn(async move {
                let _ = app_command(&program)
                    .args(["pair", "revoke", &before.device, "--json"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .await;
            });
        }
        Ok(served.address)
    }
}

/// An address on this computer.
fn local(address: &str) -> Option<Url> {
    Url::parse(address)
        .ok()
        .filter(|url| url.scheme() == "http" && url.host_str() == Some("127.0.0.1"))
}

async fn is_orca(address: &str) -> bool {
    let Some(mut url) = local(address) else {
        return false;
    };
    url.set_fragment(None);
    let Some(port) = url.port() else {
        return false;
    };
    let ask = async {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
        let request = format!(
            "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n",
            url.path()
        );
        tokio::io::AsyncWriteExt::write_all(&mut stream, request.as_bytes()).await?;
        let mut reply = Vec::new();
        stream.take(64 * 1024).read_to_end(&mut reply).await?;
        std::io::Result::Ok(reply)
    };
    matches!(
        timeout(Duration::from_secs(2), ask).await,
        Ok(Ok(reply)) if reply.starts_with(b"HTTP/1.1 200")
    )
}

async fn last_words(errors: impl tokio::io::AsyncRead + Unpin) -> String {
    let mut lines = BufReader::new(errors).lines();
    let mut last = String::new();
    while let Ok(Some(line)) = lines.next_line().await {
        if !line.trim().is_empty() {
            last = line.chars().take(300).collect();
        }
    }
    last
}

/// Ends a program with everything it started.
async fn end(id: u32) {
    let (program, arguments): (_, &[&str]) = if cfg!(windows) {
        ("taskkill", &["/T", "/F", "/PID"])
    } else {
        ("kill", &["-TERM"])
    };
    let _ = process::command(program)
        .args(arguments)
        .arg(id.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}

fn app_command(program: &Path) -> Command {
    let mut command = process::command(program);
    for (name, _) in std::env::vars_os() {
        let text = name.to_string_lossy();
        if FOREIGN.iter().any(|prefix| text.starts_with(prefix)) {
            command.env_remove(&name);
        }
    }
    if let Some(folder) = hl_engine::home_dir() {
        command.current_dir(folder);
    }
    command
}

fn installed(folders: Vec<PathBuf>, names: &[&str]) -> Option<PathBuf> {
    let path = process::path_with_user_bins()
        .or_else(|| std::env::var_os("PATH"))
        .unwrap_or_default();
    folders
        .into_iter()
        .chain(std::env::split_paths(&path))
        .flat_map(|folder| names.iter().map(move |name| folder.join(name)))
        .find(|program| program.is_file())
}

fn programs() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|folder| PathBuf::from(folder).join("Programs"))
}

fn orca() -> Option<PathBuf> {
    if cfg!(windows) {
        let folder = programs().map(|folder| folder.join("Orca/resources/bin"));
        installed(folder.into_iter().collect(), &["orca.exe", "orca.cmd"])
    } else if cfg!(target_os = "macos") {
        let folder = "/Applications/Orca.app/Contents/Resources/bin";
        installed(vec![folder.into()], &["orca"])
    } else {
        // There, `orca` is the screen reader.
        installed(Vec::new(), &["orca-ide"])
    }
}

fn t3_home() -> Option<PathBuf> {
    hl_engine::home_dir().map(|home| home.join(".t3"))
}

/// The command that T3 Code installs for itself.
fn t3() -> Option<PathBuf> {
    let name = if cfg!(windows) { "t3.cmd" } else { "t3" };
    t3_home()
        .map(|home| home.join("bin").join(name))
        .filter(|program| program.is_file())
}

async fn open_t3() -> Result<String, String> {
    let (Some(program), Some(home)) = (t3(), t3_home()) else {
        return Err("T3 Code isn't installed.".into());
    };
    let state: Value = read(&home.join("userdata").join("server-runtime.json"));
    let port = state["port"].as_u64().and_then(|port| port.try_into().ok());
    // Only its own app may start its server: two on the same threads would harm them.
    let port = match port {
        Some(port) if answers(port).await => port,
        _ => return Err("Open T3 Code first, then try again.".into()),
    };
    let output = app_command(&program)
        .args(["auth", "pairing", "create", "--json", "--ttl", "5m"])
        .args(["--label", "Hyperlattice"])
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = timeout(PATIENCE, output)
        .await
        .map_err(|_| "T3 Code gave no answer.")?
        .map_err(|error| format!("T3 Code gave no answer: {error}"))?;
    let text = String::from_utf8_lossy(&output.stdout);
    let reply: Value = text
        .find('{')
        .and_then(|start| serde_json::from_str(text[start..].trim()).ok())
        .unwrap_or_default();
    let code = reply["credential"]
        .as_str()
        .ok_or("T3 Code didn't let us in. Update it first.")?;
    Ok(format!("http://127.0.0.1:{port}/pair#token={code}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apps() -> (tempfile::TempDir, Apps) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home {
            config: dir.path().join("config"),
            data: dir.path().join("data"),
        };
        (dir, Apps::new(&home))
    }

    fn ids(apps: &[App]) -> Vec<&str> {
        apps.iter().map(|app| app.id.as_str()).collect()
    }

    #[test]
    fn reads_addresses_as_people_type_them() {
        for (typed, meant) in [
            ("example.com", "https://example.com/"),
            (" example.com/a?b=1 ", "https://example.com/a?b=1"),
            ("example.com:8443", "https://example.com:8443/"),
            ("localhost:3000", "http://localhost:3000/"),
            ("192.168.1.4:8080/x", "http://192.168.1.4:8080/x"),
            ("http://example.com", "http://example.com/"),
        ] {
            assert_eq!(address(typed).unwrap().as_str(), meant, "{typed}");
        }
        for typed in [
            "",
            "hello",
            "two words.com",
            "file:///C:/secrets.txt",
            "javascript://example.com/%0aalert(1)",
            "https://user:password@example.com",
        ] {
            assert!(address(typed).is_err(), "{typed}");
        }
    }

    #[tokio::test]
    async fn keeps_an_app_once_until_it_is_removed() {
        let (_dir, apps) = apps();
        assert!(apps.view().mine.is_empty());
        assert_eq!(apps.add("claude").unwrap(), "claude");
        // The same page, typed as an address.
        assert_eq!(apps.add("claude.ai").unwrap(), "claude");
        let own = apps.add("www.example.com:8443/board").unwrap();
        assert_eq!(apps.add("https://www.example.com:8443/board").unwrap(), own);

        let view = apps.view();
        assert_eq!(ids(&view.mine), ["claude", own.as_str()]);
        assert!(!ids(&view.more).contains(&"claude"));
        assert_eq!(view.mine[0].site.as_deref(), Some("claude.ai"));
        assert_eq!(view.mine[1].name, "example.com:8443");
        assert_eq!(
            apps.open(&own).await.unwrap(),
            "https://www.example.com:8443/board"
        );

        apps.remove(&own).await.unwrap();
        assert_eq!(ids(&apps.view().mine), ["claude"]);
        assert!(apps.open(&own).await.is_err());
        apps.remove("claude").await.unwrap();
        assert!(ids(&apps.view().more).contains(&"claude"));
    }

    #[test]
    fn keeps_a_limited_number() {
        let (_dir, apps) = apps();
        for number in 0..MAX_APPS {
            apps.add(&format!("site{number}.example.com")).unwrap();
        }
        assert!(apps.add("one-more.example.com").is_err());
        assert!(apps.add("site0.example.com").is_ok());
    }

    #[test]
    fn sends_nobody_to_the_makers_of_t3_code() {
        let (_dir, apps) = apps();
        apps.add("t3code").unwrap();
        let View { mine, more } = apps.view();
        for app in mine.iter().chain(&more) {
            let leads = [&app.site, &app.get];
            assert!(
                leads.into_iter().flatten().all(|to| !to.contains("t3.")),
                "{} leads to T3",
                app.id
            );
        }
        // On offer only if there is something to do with it.
        assert!(more.iter().all(|app| app.installed || app.get.is_some()));
    }

    #[test]
    fn opens_only_pages_of_this_computer_for_a_program() {
        assert!(local("http://127.0.0.1:6768/#token").is_some());
        for address in [
            "",
            "https://127.0.0.1:6768/",
            "http://192.168.1.4:6768/",
            "http://127.0.0.1.example.com/",
        ] {
            assert!(local(address).is_none(), "{address}");
        }
    }
}

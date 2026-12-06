use crate::attach;
use crate::client::MuxClient;
use crate::model::{CaptureFormat, PaneStatus, SplitDirection};
use crate::server::{
    read_server_file, run_server_with_webhook, server_executable, server_executable_is_companion,
    start_detached,
};
use crate::wire::{Request, Response, SpawnRequest};
use base64::Engine as _;
use clap::{Args, Subcommand, ValueEnum};
use eyre::{Result, bail, eyre};
use serde_json::json;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Subcommand)]
pub enum MuxCommand {
    #[command(about = "Create a multiplexor session with one window and one terminal pane")]
    New {
        label: Option<String>,
        #[arg(long, help = "Label the first window")]
        window: Option<String>,
        #[command(flatten)]
        spawn: SpawnArgs,
        #[arg(long)]
        json: bool,
    },
    #[command(visible_alias = "list", about = "List multiplexor sessions")]
    Ls {
        #[arg(long)]
        json: bool,
        #[arg(long, short)]
        quiet: bool,
        #[arg(long, default_value_t = true, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        short: bool,
    },
    #[command(about = "Run a command in a new multiplexor pane")]
    Run {
        #[command(flatten)]
        pane: PaneArgs,
        #[arg(long, help = "Place the pane in a split instead of a new window")]
        split: Option<SplitDirection>,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        wait: bool,
    },
    #[command(about = "Split a multiplexor pane")]
    Split {
        #[command(flatten)]
        pane: PaneArgs,
        #[arg(long, default_value = "right")]
        split: SplitDirection,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        wait: bool,
    },
    #[command(about = "Attach this terminal to a multiplexor session")]
    Attach { session: String },
    #[command(about = "Type exact bytes into a multiplexor pane")]
    Send {
        text: Option<String>,
        #[arg(long, short)]
        block: Option<String>,
        #[arg(long, short)]
        session: Option<String>,
        #[arg(long, short)]
        window: Option<String>,
    },
    #[command(about = "Send key presses to a multiplexor pane")]
    SendKey {
        keys: Vec<String>,
        #[arg(long, short)]
        block: Option<String>,
        #[arg(long, short)]
        session: Option<String>,
        #[arg(long, short)]
        window: Option<String>,
    },
    #[command(about = "Print a pane's screen and scrollback")]
    Capture {
        #[arg(long, short)]
        block: Option<String>,
        #[arg(long, short)]
        session: Option<String>,
        #[arg(long, short)]
        window: Option<String>,
        #[arg(long, value_enum, default_value_t = CliCaptureFormat::Text)]
        format: CliCaptureFormat,
        #[arg(long)]
        trim: bool,
        #[arg(long)]
        unwrap: bool,
    },
    #[command(about = "Kill multiplexor sessions and their programs")]
    Kill { sessions: Vec<String> },
    #[command(about = "Wait for a pane, window, or session to end")]
    Wait {
        target: String,
        #[arg(long, short)]
        session: Option<String>,
        #[arg(
            long,
            value_name = "DURATION",
            help = "Give up after a duration such as 10s or 5m"
        )]
        timeout: Option<String>,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Stream multiplexor events")]
    Events {
        #[arg(long, short)]
        session: Option<String>,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Emit a custom event that can trigger server-side automations")]
    Emit {
        kind: String,
        #[arg(long, short)]
        session: Option<String>,
        #[arg(long, short)]
        pane: Option<String>,
        #[arg(long, default_value = "{}", help = "JSON object attached to the event")]
        data: String,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Manage server-side event automations")]
    Automation {
        #[command(subcommand)]
        command: AutomationCommand,
    },
    #[command(about = "Focus a pane or window")]
    Focus {
        target: String,
        #[arg(long, short)]
        session: Option<String>,
    },
    #[command(about = "Zoom a pane or restore the layout")]
    Zoom {
        pane: Option<String>,
        #[arg(long, short)]
        session: Option<String>,
        #[arg(long)]
        on: bool,
        #[arg(long)]
        off: bool,
    },
    #[command(about = "Resize a pane or its split ratio")]
    Resize {
        pane: String,
        #[arg(long, short)]
        session: Option<String>,
        #[arg(long)]
        rows: Option<u16>,
        #[arg(long)]
        cols: Option<u16>,
        #[arg(long, help = "Target pane size as a percentage of its split")]
        ratio: Option<u8>,
    },
    #[command(about = "Manage multiplexor windows")]
    Window {
        #[command(subcommand)]
        command: WindowCommand,
    },
    #[command(visible_alias = "block", about = "Inspect and close multiplexor panes")]
    Pane {
        #[command(subcommand)]
        command: PaneCommand,
    },
    #[command(about = "Manage the multiplexor server")]
    Server {
        #[command(subcommand)]
        command: ServerCommand,
    },
}

#[derive(Debug, Args)]
pub struct SpawnArgs {
    #[arg(
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_name = "COMMAND"
    )]
    pub command: Vec<String>,
    #[arg(long, short)]
    pub cwd: Option<PathBuf>,
    #[arg(long)]
    pub keep_open: bool,
    #[arg(long)]
    pub shell: Option<String>,
    #[arg(long)]
    pub interactive: bool,
    #[arg(long = "env")]
    pub env: Vec<String>,
    #[arg(
        long = "label",
        id = "pane_label",
        alias = "pane-label",
        help = "Label the pane"
    )]
    pub pane_label: Option<String>,
    #[arg(long, help = "Start COMMAND directly instead of through a shell", num_args = 0..=1, require_equals = true, default_missing_value = "none")]
    pub shell_none: Option<String>,
}

impl SpawnArgs {
    fn request(&self) -> SpawnRequest {
        let mut argv = self.command.clone();
        if argv.first().is_some_and(|arg| arg == "--") {
            argv.remove(0);
        }
        SpawnRequest {
            argv,
            cwd: self.cwd.as_ref().map(|path| path.display().to_string()),
            keep_open: self.keep_open,
            shell: self.shell.clone().filter(|shell| shell != "none"),
            shell_none: self.shell_none.as_deref() == Some("none")
                || self.shell.as_deref() == Some("none"),
            interactive: self.interactive,
            env: self.env.clone(),
            label: self.pane_label.clone(),
        }
    }
}

#[derive(Debug, Args)]
pub struct PaneArgs {
    #[command(flatten)]
    pub spawn: SpawnArgs,
    #[arg(long, default_value_t = 50)]
    pub ratio: u8,
    #[arg(long, short)]
    pub block: Option<String>,
    #[arg(long, short)]
    pub session: Option<String>,
    #[arg(long, short)]
    pub window: Option<String>,
    #[arg(long, default_value_t = true, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub focus: bool,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum CliCaptureFormat {
    Text,
    Html,
    Vt,
}

impl From<CliCaptureFormat> for CaptureFormat {
    fn from(value: CliCaptureFormat) -> Self {
        match value {
            CliCaptureFormat::Text => Self::Text,
            CliCaptureFormat::Html => Self::Html,
            CliCaptureFormat::Vt => Self::Vt,
        }
    }
}

#[derive(Debug, Args)]
pub struct AutomationAddArgs {
    name: String,
    #[arg(long, short)]
    event: Option<String>,
    #[arg(
        long = "match",
        value_name = "KEY=VALUE",
        help = "Require a matching event payload value; keys may use dot paths"
    )]
    event_match: Vec<String>,
    #[arg(long, short)]
    session: Option<String>,
    #[arg(long, help = "Remove the automation after its first match")]
    once: bool,
    #[arg(long, help = "Skip a run while a previous run is still executing")]
    no_overlap: bool,
    #[arg(
        long,
        value_name = "DURATION",
        help = "Also run periodically, using a duration such as 30s or 5m"
    )]
    every: Option<String>,
    #[arg(
        long,
        value_name = "DURATION",
        help = "Stop each run after a duration such as 30s or 5m"
    )]
    timeout: Option<String>,
    #[arg(long, default_value_t = 0, help = "Retry a failed run this many times")]
    retries: u32,
    #[arg(
        long,
        value_name = "DURATION",
        help = "Wait between retries, using a duration such as 1s or 5m"
    )]
    retry_delay: Option<String>,
    #[arg(
        long,
        help = "Capture bounded stdout and stderr for `automation output` and JSON listings"
    )]
    capture_output: bool,
    #[arg(
        long,
        value_name = "DURATION",
        help = "Skip additional starts for this long after each start"
    )]
    cooldown: Option<String>,
    #[arg(long, value_name = "PATH", help = "Run commands in this directory")]
    cwd: Option<String>,
    #[arg(
        long = "env",
        value_name = "NAME=VALUE",
        help = "Add an environment variable to automation commands"
    )]
    env: Vec<String>,
    #[arg(
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_name = "COMMAND"
    )]
    command: Vec<String>,
}

#[derive(Debug, Subcommand)]
pub enum AutomationCommand {
    #[command(about = "Run a command whenever a matching multiplexor event occurs")]
    Add(Box<AutomationAddArgs>),
    #[command(visible_alias = "list", about = "List server-side automations")]
    Ls {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Print captured output for an automation")]
    Output {
        target: String,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Run automations immediately by id or name")]
    Run { targets: Vec<String> },
    #[command(about = "Remove automations by id or name")]
    Remove { targets: Vec<String> },
}

#[derive(Debug, Subcommand)]
pub enum WindowCommand {
    New {
        #[command(flatten)]
        spawn: SpawnArgs,
        #[arg(long, short)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    #[command(visible_alias = "list")]
    Ls {
        #[arg(long, short)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    Inspect {
        target: String,
        #[arg(long, short)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    Close {
        target: String,
        #[arg(long, short)]
        session: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum PaneCommand {
    #[command(visible_alias = "list")]
    Ls {
        #[arg(long, short)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    Inspect {
        target: String,
        #[arg(long, short)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    Close {
        targets: Vec<String>,
        #[arg(long, short)]
        session: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ServerCommand {
    Run {
        #[arg(long, hide = true)]
        root: Option<PathBuf>,
        #[arg(long, default_value_t = crate::model::DEFAULT_SCROLLBACK)]
        scrollback: usize,
        #[arg(
            long,
            value_name = "ADDR",
            help = "Enable token-authenticated HTTP webhooks on an address such as 127.0.0.1:8787"
        )]
        webhook_listen: Option<String>,
    },
    Start,
    Status {
        #[arg(long)]
        json: bool,
    },
    Stop,
}

pub async fn run_mux(root: PathBuf, command: MuxCommand) -> Result<()> {
    if let MuxCommand::Server {
        command:
            ServerCommand::Run {
                root: server_root,
                scrollback,
                webhook_listen,
            },
    } = command
    {
        let root = server_root.unwrap_or(root);
        #[cfg(unix)]
        if server_executable_is_companion() {
            use std::os::unix::process::CommandExt as _;
            let mut command = std::process::Command::new(server_executable());
            command
                .arg("--root")
                .arg(&root)
                .arg("--scrollback")
                .arg(scrollback.to_string());
            if let Some(address) = webhook_listen {
                command.arg("--webhook-listen").arg(address);
            }
            let error = command.exec();
            return Err(error.into());
        }
        return run_server_with_webhook(root, scrollback, webhook_listen.as_deref()).await;
    }
    if matches!(
        command,
        MuxCommand::Server {
            command: ServerCommand::Start
        }
    ) {
        start_detached(&root).await?;
        return Ok(());
    }
    let autostart = !matches!(
        command,
        MuxCommand::Server {
            command: ServerCommand::Status { .. } | ServerCommand::Stop
        }
    );
    let client = Arc::new(MuxClient::connect_root(&root, autostart).await?);
    match command {
        MuxCommand::New {
            label,
            window,
            spawn,
            json,
        } => {
            let response = client
                .request(Request::NewSession {
                    label,
                    window_label: window,
                    spawn: spawn.request(),
                })
                .await?;
            let Response::CreatedSession(created) = response else {
                bail!("unexpected mux response");
            };
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "session_id": created.session_id,
                        "initial_windows": [{"window_id": created.window_id, "block_ids": created.pane_ids, "revision": 1}],
                    }))?
                );
            } else {
                println!("{}", created.session_id);
            }
        }
        MuxCommand::Ls { json, quiet, short } => {
            let Response::Sessions(mut sessions) = client.request(Request::ListSessions).await?
            else {
                bail!("unexpected mux response");
            };
            sessions.sort_by(|a, b| a.label.cmp(&b.label).then(a.id.as_str().cmp(b.id.as_str())));
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"sessions": sessions}))?
                );
            } else if quiet {
                for session in sessions {
                    println!(
                        "{}",
                        if short {
                            session.id.short()
                        } else {
                            session.id.as_str()
                        }
                    );
                }
            } else {
                println!("LABEL\tID\tWINDOWS\tPANES");
                for session in sessions {
                    println!(
                        "{}\t{}\t{}\t{}",
                        session.label.unwrap_or_else(|| "-".into()),
                        if short {
                            session.id.short()
                        } else {
                            session.id.as_str()
                        },
                        session.windows,
                        session.panes
                    );
                }
            }
        }
        MuxCommand::Run {
            pane,
            split,
            json,
            wait,
        } => {
            run_or_split(&client, pane, split, true, json, wait).await?;
        }
        MuxCommand::Split {
            pane,
            split,
            json,
            wait,
        } => {
            run_or_split(&client, pane, Some(split), false, json, wait).await?;
        }
        MuxCommand::Attach { session } => attach::attach(client, &session).await?,
        MuxCommand::Send {
            text,
            block,
            session,
            window,
        } => {
            let _ = window;
            let bytes = match text {
                Some(text) => text.into_bytes(),
                None => {
                    let mut bytes = Vec::new();
                    std::io::stdin().read_to_end(&mut bytes)?;
                    bytes
                }
            };
            input(&client, block, session, &bytes).await?;
        }
        MuxCommand::SendKey {
            keys,
            block,
            session,
            window,
        } => {
            let _ = window;
            for key in keys {
                let bytes = key_bytes(&key).ok_or_else(|| eyre!("unknown key: {key}"))?;
                input(&client, block.clone(), session.clone(), &bytes).await?;
            }
        }
        MuxCommand::Capture {
            block,
            session,
            window,
            format,
            trim,
            unwrap,
        } => {
            let Response::Capture(capture) = client
                .request(Request::Capture {
                    pane: block,
                    session,
                    window,
                    format: format.into(),
                    trim,
                    unwrap,
                })
                .await?
            else {
                bail!("unexpected mux response");
            };
            let bytes = base64::engine::general_purpose::STANDARD.decode(capture.bytes_base64)?;
            std::io::stdout().write_all(&bytes)?;
            std::io::stdout().flush()?;
        }
        MuxCommand::Kill { sessions } => {
            client
                .request(Request::KillSessions { targets: sessions })
                .await?;
        }
        MuxCommand::Wait {
            target,
            session,
            timeout,
            json,
        } => {
            let timeout_ms = timeout.as_deref().map(parse_duration_ms).transpose()?;
            let Response::Wait(wait) = client
                .request(Request::Wait {
                    target,
                    session,
                    timeout_ms,
                })
                .await?
            else {
                bail!("unexpected mux response");
            };
            if json {
                println!("{}", serde_json::to_string(&wait)?);
            }
            if wait.timed_out || wait.exit_status.is_none() {
                std::process::exit(1);
            }
            std::process::exit((wait.exit_status.unwrap() % 256 + 256) % 256);
        }
        MuxCommand::Events { session, all, json } => {
            client
                .request(Request::SubscribeEvents { session, all })
                .await?;
            let mut events = client.events();
            while let Ok(event) = events.recv().await {
                if json {
                    println!("{}", serde_json::to_string(&event)?);
                } else {
                    println!(
                        "{}  {}  {}  {}",
                        event.at.format("%H:%M:%S"),
                        event.kind,
                        event.pane.as_ref().map(|id| id.short()).unwrap_or("-"),
                        event.session.as_ref().map(|id| id.short()).unwrap_or("-")
                    );
                }
                use std::io::Write as _;
                let _ = std::io::stdout().flush();
            }
        }
        MuxCommand::Emit {
            kind,
            session,
            pane,
            data,
            json,
        } => {
            let data = serde_json::from_str(&data)
                .map_err(|error| eyre!("--data must be valid JSON: {error}"))?;
            let Response::Event(event) = client
                .request(Request::EmitEvent {
                    kind,
                    session,
                    pane,
                    data,
                })
                .await?
            else {
                bail!("unexpected mux response");
            };
            if json {
                println!("{}", serde_json::to_string(&event)?);
            } else {
                println!("emitted {}", event.kind);
            }
        }
        MuxCommand::Automation { command } => automation_command(&client, command).await?,
        MuxCommand::Focus { target, session } => {
            client.request(Request::Focus { session, target }).await?;
        }
        MuxCommand::Zoom {
            pane,
            session,
            on,
            off,
        } => {
            if on && off {
                bail!("choose only one of --on and --off");
            }
            client
                .request(Request::Zoom {
                    session,
                    pane,
                    on: on.then_some(true).or(off.then_some(false)),
                })
                .await?;
        }
        MuxCommand::Resize {
            pane,
            session,
            rows,
            cols,
            ratio,
        } => {
            if let Some(ratio) = ratio {
                client
                    .request(Request::ResizeSplit {
                        pane,
                        session,
                        ratio,
                    })
                    .await?;
            } else {
                let rows = rows.ok_or_else(|| eyre!("pass --rows and --cols, or --ratio"))?;
                let cols = cols.ok_or_else(|| eyre!("pass --rows and --cols, or --ratio"))?;
                client
                    .request(Request::ResizePane {
                        pane,
                        session,
                        rows,
                        cols,
                    })
                    .await?;
            }
        }
        MuxCommand::Window { command } => window_command(&client, command).await?,
        MuxCommand::Pane { command } => pane_command(&client, command).await?,
        MuxCommand::Server { command } => server_command(&client, &root, command).await?,
    }
    Ok(())
}

async fn run_or_split(
    client: &Arc<MuxClient>,
    pane: PaneArgs,
    split: Option<SplitDirection>,
    new_window: bool,
    json: bool,
    wait: bool,
) -> Result<()> {
    let spawn = pane.spawn.request();
    let response = client
        .request(Request::CreatePane {
            session: pane.session,
            window: pane.window,
            anchor: pane.block,
            direction: split,
            ratio: pane.ratio,
            new_window: new_window && split.is_none(),
            focus: pane.focus,
            spawn,
        })
        .await?;
    let Response::CreatedPane(created) = response else {
        bail!("unexpected mux response");
    };
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "window_id": created.window_id,
                "block_ids": created.pane_ids,
                "revision": created.revision,
            }))?
        );
    } else {
        for pane in &created.pane_ids {
            println!("{pane}");
        }
    }
    if wait && let Some(pane) = created.pane_ids.first() {
        let Response::Wait(result) = client
            .request(Request::Wait {
                target: pane.to_string(),
                session: Some(created.session_id.to_string()),
                timeout_ms: None,
            })
            .await?
        else {
            bail!("unexpected mux response");
        };
        std::process::exit(result.exit_status.unwrap_or(1));
    }
    Ok(())
}

async fn input(
    client: &Arc<MuxClient>,
    block: Option<String>,
    session: Option<String>,
    bytes: &[u8],
) -> Result<()> {
    let pane = match block {
        Some(block) => block,
        None => focused_pane(client, session.clone()).await?,
    };
    client
        .request(Request::Input {
            pane,
            session,
            data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        })
        .await?;
    Ok(())
}

async fn focused_pane(client: &Arc<MuxClient>, session: Option<String>) -> Result<String> {
    let Response::Panes(panes) = client
        .request(Request::ListPanes {
            session: session.clone(),
        })
        .await?
    else {
        bail!("unexpected mux response");
    };
    if let Some(pane) = panes.first().map(|pane| pane.id.to_string()) {
        // The server already resolves an empty pane target to the focused pane;
        // this branch is retained for clarity but prefer the server's active window
        // when it is available through the window list.
        let Response::Windows(windows) = client.request(Request::ListWindows { session }).await?
        else {
            bail!("unexpected mux response");
        };
        if let Some(window) = windows.iter().find(|window| window.active)
            && let Some(focused) = &window.focused_pane
        {
            return Ok(focused.to_string());
        }
        return Ok(pane);
    }
    Err(eyre!("no pane is focused"))
}

fn key_bytes(key: &str) -> Option<Vec<u8>> {
    let lower = key.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("ctrl+") {
        let ch = rest.chars().next()?;
        if ch.is_ascii_lowercase() {
            return Some(vec![ch as u8 - b'a' + 1]);
        }
    }
    Some(match lower.as_str() {
        "enter" | "return" => vec![b'\r'],
        "tab" => vec![b'\t'],
        "escape" | "esc" => vec![0x1b],
        "backspace" => vec![0x7f],
        "up" => b"\x1b[A".to_vec(),
        "down" => b"\x1b[B".to_vec(),
        "right" => b"\x1b[C".to_vec(),
        "left" => b"\x1b[D".to_vec(),
        "home" => b"\x1b[H".to_vec(),
        "end" => b"\x1b[F".to_vec(),
        "delete" => b"\x1b[3~".to_vec(),
        "pageup" => b"\x1b[5~".to_vec(),
        "pagedown" => b"\x1b[6~".to_vec(),
        "space" => vec![b' '],
        _ if lower.len() == 1 => lower.into_bytes(),
        _ => return None,
    })
}

fn parse_duration_ms(value: &str) -> Result<u64> {
    let (number, scale) = if let Some(value) = value.strip_suffix("ms") {
        (value, 1)
    } else if let Some(value) = value.strip_suffix('s') {
        (value, 1_000)
    } else if let Some(value) = value.strip_suffix('m') {
        (value, 60_000)
    } else {
        (value, 1_000)
    };
    Ok(number.parse::<u64>()? * scale)
}

async fn automation_command(client: &Arc<MuxClient>, command: AutomationCommand) -> Result<()> {
    match command {
        AutomationCommand::Add(args) => {
            let AutomationAddArgs {
                name,
                event,
                event_match,
                session,
                once,
                no_overlap,
                every,
                timeout,
                retries,
                retry_delay,
                capture_output,
                cooldown,
                cwd,
                env,
                mut command,
            } = *args;
            if command.first().is_some_and(|arg| arg == "--") {
                command.remove(0);
            }
            if command.is_empty() {
                bail!("pass a command after the automation options");
            }
            let every_secs = every
                .as_deref()
                .map(|value| {
                    let milliseconds = parse_duration_ms(value)?;
                    if milliseconds == 0 {
                        bail!("automation interval must be positive");
                    }
                    Ok(milliseconds.div_ceil(1_000))
                })
                .transpose()?;
            let timeout_secs = timeout
                .as_deref()
                .map(|value| {
                    let milliseconds = parse_duration_ms(value)?;
                    if milliseconds == 0 {
                        bail!("automation timeout must be positive");
                    }
                    Ok(milliseconds.div_ceil(1_000))
                })
                .transpose()?;
            let mut retry_delay_secs = retry_delay
                .as_deref()
                .map(|value| {
                    parse_duration_ms(value).map(|milliseconds| milliseconds.div_ceil(1_000))
                })
                .transpose()?;
            if retries > 0 && retry_delay_secs.is_none() {
                retry_delay_secs = Some(1);
            }
            let cooldown_secs = cooldown
                .as_deref()
                .map(|value| {
                    let milliseconds = parse_duration_ms(value)?;
                    if milliseconds == 0 {
                        bail!("automation cooldown must be positive");
                    }
                    Ok(milliseconds.div_ceil(1_000))
                })
                .transpose()?;
            let cwd = cwd
                .map(|path| {
                    let path = PathBuf::from(path);
                    if path.is_absolute() {
                        Ok(path)
                    } else {
                        std::env::current_dir().map(|cwd| cwd.join(path))
                    }
                })
                .transpose()?
                .map(|path| path.display().to_string());
            let event = event
                .or_else(|| every_secs.map(|_| "automation_scheduled".into()))
                .ok_or_else(|| eyre!("pass --event or --every"))?;
            let Response::Automation(automation) = client
                .request(Request::AutomationAdd {
                    name,
                    event,
                    event_match,
                    session,
                    once,
                    no_overlap,
                    every_secs,
                    timeout_secs,
                    retries,
                    retry_delay_secs,
                    capture_output,
                    cooldown_secs,
                    cwd,
                    env,
                    command,
                })
                .await?
            else {
                bail!("unexpected mux response");
            };
            println!("{}", automation.id);
        }
        AutomationCommand::Ls { json } => {
            let Response::Automations(mut automations) =
                client.request(Request::AutomationList).await?
            else {
                bail!("unexpected mux response");
            };
            automations.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
            if json {
                println!("{}", serde_json::to_string_pretty(&automations)?);
            } else {
                println!("NAME\tID\tEVENT\tEVERY\tTIMEOUT\tRUNS\tOK\tFAIL\tLAST\tCOMMAND");
                for automation in automations {
                    let last = automation
                        .last_error
                        .map(|error| format!("error: {error}"))
                        .or_else(|| automation.last_exit_status.map(|status| status.to_string()))
                        .unwrap_or_else(|| "-".into());
                    let every = automation
                        .every_secs
                        .map(|seconds| format!("{seconds}s"))
                        .unwrap_or_else(|| "-".into());
                    let timeout = automation
                        .timeout_secs
                        .map(|seconds| format!("{seconds}s"))
                        .unwrap_or_else(|| "-".into());
                    println!(
                        "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                        automation.name,
                        automation.id,
                        automation.event,
                        every,
                        timeout,
                        automation.runs,
                        automation.success_count,
                        automation.failure_count,
                        last,
                        automation.command.join(" ")
                    );
                }
            }
        }
        AutomationCommand::Output { target, json } => {
            let Response::Automations(automations) =
                client.request(Request::AutomationList).await?
            else {
                bail!("unexpected mux response");
            };
            let matches: Vec<_> = automations
                .iter()
                .filter(|automation| {
                    automation.id == target
                        || automation.name == target
                        || automation.id.ends_with(&target)
                })
                .collect();
            let automation = match matches.len() {
                0 => bail!("automation not found: {target}"),
                1 => matches[0],
                _ => bail!("automation target is ambiguous: {target}"),
            };
            if !automation.capture_output {
                bail!("automation was not added with --capture-output");
            }
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "id": automation.id,
                        "name": automation.name,
                        "stdout": automation.last_stdout,
                        "stderr": automation.last_stderr,
                        "truncated": automation.last_output_truncated,
                    }))?
                );
            } else {
                print!("{}", automation.last_stdout);
                eprint!("{}", automation.last_stderr);
                if automation.last_output_truncated {
                    eprintln!("[output truncated to the last 16 KiB per stream]");
                }
            }
        }
        AutomationCommand::Run { targets } => {
            client
                .request(Request::AutomationTrigger { targets })
                .await?;
        }
        AutomationCommand::Remove { targets } => {
            client
                .request(Request::AutomationRemove { targets })
                .await?;
        }
    }
    Ok(())
}

async fn window_command(client: &Arc<MuxClient>, command: WindowCommand) -> Result<()> {
    match command {
        WindowCommand::New {
            spawn,
            session,
            json,
        } => {
            let response = client
                .request(Request::CreatePane {
                    session,
                    window: None,
                    anchor: None,
                    direction: None,
                    ratio: 50,
                    new_window: true,
                    focus: true,
                    spawn: spawn.request(),
                })
                .await?;
            print_created(response, json)?;
        }
        WindowCommand::Ls { session, json } => {
            let Response::Windows(windows) =
                client.request(Request::ListWindows { session }).await?
            else {
                bail!("unexpected mux response");
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&windows)?);
            } else {
                println!("#\tLABEL\tID\tPANES\tACTIVE");
                for (index, window) in windows.iter().enumerate() {
                    println!(
                        "{}\t{}\t{}\t{}\t{}",
                        index + 1,
                        window.label.clone().unwrap_or_else(|| "-".into()),
                        window.id.short(),
                        window.panes.len(),
                        if window.active { "*" } else { "" }
                    );
                }
            }
        }
        WindowCommand::Inspect {
            target,
            session,
            json,
        } => {
            let target_session =
                session.ok_or_else(|| eyre!("pass --session when inspecting a window"))?;
            let Response::Session(inspection) = client
                .request(Request::InspectSession {
                    target: target_session,
                })
                .await?
            else {
                bail!("unexpected mux response");
            };
            let index = target
                .parse::<usize>()
                .ok()
                .map(|index| index.saturating_sub(1));
            let window = inspection
                .windows
                .iter()
                .find(|window| {
                    index.is_some_and(|target_index| {
                        inspection
                            .windows
                            .iter()
                            .position(|candidate| candidate.id == window.id)
                            == Some(target_index)
                    }) || window.id.as_str() == target
                        || window.id.short() == target
                        || window.label.as_deref() == Some(target.as_str())
                })
                .ok_or_else(|| eyre!("window not found: {target}"))?;
            if json {
                println!("{}", serde_json::to_string_pretty(window)?);
            } else {
                println!("window: {}", window.id);
                println!(
                    "label: {}",
                    window.label.clone().unwrap_or_else(|| "-".into())
                );
                println!("active: {}", window.active);
                println!("panes: {}", window.panes.len());
            }
        }
        WindowCommand::Close { target, session } => {
            client
                .request(Request::CloseWindow { target, session })
                .await?;
        }
    }
    Ok(())
}

async fn pane_command(client: &Arc<MuxClient>, command: PaneCommand) -> Result<()> {
    match command {
        PaneCommand::Ls { session, json } => {
            let Response::Panes(panes) = client.request(Request::ListPanes { session }).await?
            else {
                bail!("unexpected mux response");
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&panes)?);
            } else {
                println!("ID\tLABEL\tSTATUS\tSIZE\tWINDOW");
                for pane in panes {
                    println!(
                        "{}\t{}\t{}\t{}x{}\t{}",
                        pane.id.short(),
                        pane.label.unwrap_or_else(|| "-".into()),
                        status_text(&pane.status),
                        pane.cols,
                        pane.rows,
                        pane.window
                            .map(|id| id.short().to_owned())
                            .unwrap_or_else(|| "-".into())
                    );
                }
            }
        }
        PaneCommand::Inspect {
            target,
            session,
            json,
        } => {
            let Response::Pane(pane) = client
                .request(Request::InspectPane { target, session })
                .await?
            else {
                bail!("unexpected mux response");
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&pane)?);
            } else {
                println!("pane: {}", pane.id);
                println!("session: {}", pane.session);
                println!(
                    "window: {}",
                    pane.window
                        .map(|id| id.to_string())
                        .unwrap_or_else(|| "-".into())
                );
                println!("label: {}", pane.label.unwrap_or_else(|| "-".into()));
                println!("status: {}", status_text(&pane.status));
                println!("size: {}x{}", pane.cols, pane.rows);
                println!("output-bytes: {}", pane.output_bytes);
                println!("title: {}", pane.title.unwrap_or_else(|| "-".into()));
                println!("cwd: {}", pane.cwd.unwrap_or_else(|| "-".into()));
                println!("command: {}", pane.command.join(" "));
            }
        }
        PaneCommand::Close { targets, session } => {
            client
                .request(Request::ClosePanes { targets, session })
                .await?;
        }
    }
    Ok(())
}

fn status_text(status: &PaneStatus) -> String {
    match status {
        PaneStatus::Running => "running".into(),
        PaneStatus::Exited(code) => format!("exited({code})"),
        PaneStatus::Closed => "closed".into(),
    }
}

fn print_created(response: Response, json: bool) -> Result<()> {
    let Response::CreatedPane(created) = response else {
        bail!("unexpected mux response");
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&created)?);
    } else {
        println!("{}", created.window_id);
    }
    Ok(())
}

async fn server_command(
    client: &Arc<MuxClient>,
    root: &Path,
    command: ServerCommand,
) -> Result<()> {
    match command {
        ServerCommand::Run { .. } | ServerCommand::Start => unreachable!(),
        ServerCommand::Status { json } => {
            let file = read_server_file(root);
            let status = client.request(Request::ServerStatus).await;
            match (status, file) {
                (Ok(Response::ServerStatus(status)), _) => {
                    if json {
                        println!("{}", serde_json::to_string_pretty(&status)?);
                    } else {
                        println!("endpoint: {}", status.endpoint);
                        println!("pid: {}", status.pid);
                        println!("version: {}", status.version);
                        println!("sessions: {}", status.sessions);
                        println!("panes: {}", status.panes);
                    }
                }
                (_, Some(file)) => {
                    println!(
                        "server file exists for a stopped server at {}",
                        file.endpoint
                    );
                }
                _ => println!("mux server is not running"),
            }
        }
        ServerCommand::Stop => {
            let _ = client.request(Request::ServerStop).await;
            println!("mux server stopping");
        }
    }
    Ok(())
}

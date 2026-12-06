use crate::attach;
use crate::client::MuxClient;
use crate::model::{CaptureFormat, PaneStatus, SplitDirection};
use crate::server::{
    read_server_file, run_server, server_executable, server_executable_is_companion, start_detached,
};
use crate::wire::{Request, Response, SpawnRequest};
use base64::Engine as _;
use clap::{Args, Subcommand, ValueEnum};
use eyre::{Result, bail, eyre};
use serde::Deserialize;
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
    #[command(about = "Create a multiplexor session from a TOML layout profile")]
    Profile {
        path: PathBuf,
        #[arg(long, help = "Override the profile session label")]
        label: Option<String>,
        #[arg(long)]
        json: bool,
        #[arg(
            long,
            help = "Print the validated profile plan without creating a session"
        )]
        dry_run: bool,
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
            },
    } = command
    {
        let root = server_root.unwrap_or(root);
        #[cfg(unix)]
        if server_executable_is_companion() {
            use std::os::unix::process::CommandExt as _;
            let error = std::process::Command::new(server_executable())
                .arg("--root")
                .arg(&root)
                .arg("--scrollback")
                .arg(scrollback.to_string())
                .exec();
            return Err(error.into());
        }
        return run_server(root, scrollback).await;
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
        MuxCommand::Profile {
            path,
            label,
            json,
            dry_run,
        } => {
            apply_profile(&client, &path, label, json, dry_run).await?;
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
            window_label: None,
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

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct MuxProfile {
    label: Option<String>,
    window: Vec<ProfileWindow>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ProfileWindow {
    label: Option<String>,
    pane: Vec<ProfilePane>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ProfilePane {
    command: Vec<String>,
    cwd: Option<PathBuf>,
    keep_open: bool,
    shell: Option<String>,
    shell_none: bool,
    interactive: bool,
    env: Vec<String>,
    label: Option<String>,
    direction: Option<String>,
    ratio: Option<u8>,
    focus: Option<bool>,
}

impl ProfilePane {
    fn spawn(&self) -> SpawnRequest {
        SpawnRequest {
            argv: self.command.clone(),
            cwd: self.cwd.as_ref().map(|path| path.display().to_string()),
            keep_open: self.keep_open,
            shell: self.shell.clone().filter(|shell| shell != "none"),
            shell_none: self.shell_none || self.shell.as_deref() == Some("none"),
            interactive: self.interactive,
            env: self.env.clone(),
            label: self.label.clone(),
        }
    }
}

fn profile_direction(value: Option<&str>) -> Result<SplitDirection> {
    match value.unwrap_or("right") {
        "right" => Ok(SplitDirection::Right),
        "left" => Ok(SplitDirection::Left),
        "above" => Ok(SplitDirection::Above),
        "below" => Ok(SplitDirection::Below),
        value => bail!("unknown profile split direction {value}"),
    }
}

fn validate_profile(profile: &MuxProfile) -> Result<()> {
    if profile.window.is_empty() {
        bail!("profile must contain at least one [[window]]");
    }
    for window in &profile.window {
        if window.pane.is_empty() {
            bail!("each profile window must contain at least one [[window.pane]]");
        }
        for pane in &window.pane {
            if let Some(ratio) = pane.ratio
                && !(1..=99).contains(&ratio)
            {
                bail!("profile pane ratios must be between 1 and 99");
            }
            if let Some(direction) = pane.direction.as_deref() {
                profile_direction(Some(direction))?;
            }
        }
    }
    Ok(())
}

fn load_profile(path: &Path) -> Result<MuxProfile> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| eyre!("could not read profile {}: {error}", path.display()))?;
    let profile: MuxProfile = toml::from_str(&text)
        .map_err(|error| eyre!("could not parse profile {}: {error}", path.display()))?;
    validate_profile(&profile)?;
    Ok(profile)
}

fn profile_plan(profile: &MuxProfile, label: Option<&str>) -> serde_json::Value {
    json!({
        "label": label.or(profile.label.as_deref()),
        "windows": profile.window.iter().map(|window| json!({
            "label": window.label,
            "panes": window.pane.iter().map(|pane| json!({
                "command": pane.command,
                "cwd": pane.cwd,
                "label": pane.label,
                "direction": pane.direction,
                "ratio": pane.ratio.unwrap_or(50),
                "focus": pane.focus,
                "env": pane.env,
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    })
}

async fn apply_profile(
    client: &Arc<MuxClient>,
    path: &Path,
    label: Option<String>,
    json_output: bool,
    dry_run: bool,
) -> Result<()> {
    let profile = load_profile(path)?;
    if dry_run {
        println!(
            "{}",
            serde_json::to_string_pretty(&profile_plan(&profile, label.as_deref()))?
        );
        return Ok(());
    }
    let first_window = &profile.window[0];
    let first_pane = &first_window.pane[0];
    let response = client
        .request(Request::NewSession {
            label: label.or(profile.label),
            window_label: first_window.label.clone(),
            spawn: first_pane.spawn(),
        })
        .await?;
    let Response::CreatedSession(created) = response else {
        bail!("unexpected mux response");
    };
    let session = created.session_id.to_string();
    let mut current_window = created.window_id.to_string();
    let mut anchor = created.pane_ids[0].to_string();
    let mut current_pane_ids = created.pane_ids.clone();
    let mut windows = vec![json!({
        "window_id": created.window_id,
        "pane_ids": created.pane_ids,
    })];

    for (window_index, window) in profile.window.iter().enumerate() {
        for (pane_index, pane) in window.pane.iter().enumerate() {
            if window_index == 0 && pane_index == 0 {
                continue;
            }
            let new_window = pane_index == 0;
            let response = client
                .request(Request::CreatePane {
                    session: Some(session.clone()),
                    window: (!new_window).then(|| current_window.clone()),
                    window_label: new_window.then(|| window.label.clone()).flatten(),
                    anchor: (!new_window).then(|| anchor.clone()),
                    direction: (!new_window)
                        .then(|| profile_direction(pane.direction.as_deref()))
                        .transpose()?,
                    ratio: pane.ratio.unwrap_or(50),
                    new_window,
                    focus: pane.focus.unwrap_or(new_window),
                    spawn: pane.spawn(),
                })
                .await?;
            let Response::CreatedPane(created) = response else {
                bail!("unexpected mux response");
            };
            if new_window {
                current_window = created.window_id.to_string();
                current_pane_ids.clear();
                if window_index != 0 {
                    windows.push(json!({
                        "window_id": created.window_id,
                        "pane_ids": [],
                    }));
                }
            }
            anchor = created.pane_ids[0].to_string();
            current_pane_ids.push(created.pane_ids[0].clone());
            if let Some(last) = windows.last_mut() {
                last["pane_ids"] = json!(current_pane_ids);
            }
        }
    }

    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "session_id": created.session_id,
                "windows": windows,
            }))?
        );
    } else {
        println!("{session}");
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
                    window_label: None,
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

#[cfg(test)]
mod profile_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn profiles_validate_layouts() {
        let profile: MuxProfile = toml::from_str(
            r##"
label = "dev"
[[window]]
label = "main"
[[window.pane]]
command = ["bash"]
[[window.pane]]
direction = "below"
ratio = 30
command = ["htop"]
"##,
        )
        .unwrap();
        validate_profile(&profile).unwrap();
        assert_eq!(profile.window[0].pane[1].spawn().argv, vec!["htop"]);
        let invalid: MuxProfile = toml::from_str("[[window]]\nlabel='x'\n").unwrap();
        assert!(validate_profile(&invalid).is_err());
    }

    #[tokio::test]
    async fn profiles_create_multiwindow_layouts() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("mux");
        tokio::spawn(run_server(root.clone(), 20));
        let deadline = Instant::now() + Duration::from_secs(5);
        let client = loop {
            if let Ok(client) = MuxClient::connect_root(&root, false).await {
                break Arc::new(client);
            }
            assert!(Instant::now() < deadline, "server did not start");
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let profile = temp.path().join("profile.toml");
        std::fs::write(
            &profile,
            r##"
label = "profiled"
[[window]]
label = "main"
[[window.pane]]
command = []
[[window.pane]]
direction = "right"
command = []
[[window]]
label = "logs"
[[window.pane]]
command = []
"##,
        )
        .unwrap();
        apply_profile(&client, &profile, None, true, false)
            .await
            .unwrap();
        let Response::Sessions(sessions) = client.request(Request::ListSessions).await.unwrap()
        else {
            panic!("unexpected response");
        };
        let session = sessions
            .iter()
            .find(|session| session.label.as_deref() == Some("profiled"))
            .unwrap();
        let Response::Windows(windows) = client
            .request(Request::ListWindows {
                session: Some(session.id.to_string()),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label.as_deref(), Some("main"));
        assert_eq!(windows[0].panes.len(), 2);
        assert_eq!(windows[1].label.as_deref(), Some("logs"));
        assert_eq!(windows[1].panes.len(), 1);
    }
}

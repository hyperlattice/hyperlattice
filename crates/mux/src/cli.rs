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
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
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
    #[command(about = "Clone a multiplexor session, its layout, and its launch commands")]
    Clone {
        session: String,
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        json: bool,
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
    #[command(about = "Export and import portable multiplexor workspaces")]
    Workspace {
        #[command(subcommand)]
        command: WorkspaceCommand,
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

#[derive(Debug, Subcommand)]
pub enum WorkspaceCommand {
    #[command(about = "Write workspace layout and launch commands as JSON")]
    Export {
        #[arg(long, short)]
        session: Option<String>,
        #[arg(long, short)]
        output: Option<PathBuf>,
    },
    #[command(about = "Recreate a workspace exported on this or another machine")]
    Import {
        file: PathBuf,
        #[arg(long, help = "Prefix imported session labels")]
        label_prefix: Option<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct WorkspaceExport {
    version: u32,
    exported_at: String,
    sessions: Vec<WorkspaceSession>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct WorkspaceSession {
    label: Option<String>,
    windows: Vec<WorkspaceWindow>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct WorkspaceWindow {
    label: Option<String>,
    active: bool,
    focused_pane: Option<crate::model::PaneId>,
    layout: crate::model::Layout,
    panes: Vec<WorkspacePane>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct WorkspacePane {
    id: crate::model::PaneId,
    launch: crate::model::PaneLaunch,
}

impl WorkspacePane {
    fn spawn(&self) -> SpawnRequest {
        SpawnRequest {
            argv: self.launch.argv.clone(),
            cwd: self.launch.cwd.clone(),
            keep_open: self.launch.keep_open,
            shell: self.launch.shell.clone(),
            shell_none: self.launch.shell_none,
            interactive: self.launch.interactive,
            env: self.launch.env.clone(),
            label: self.launch.label.clone(),
        }
    }
}

struct SplitAction {
    anchor: crate::model::PaneId,
    pane: crate::model::PaneId,
    axis: crate::model::SplitAxis,
    first_ratio: u8,
}

fn first_layout_pane(layout: &crate::model::Layout) -> crate::model::PaneId {
    match layout {
        crate::model::Layout::Pane(pane) => pane.clone(),
        crate::model::Layout::Split { first, .. } => first_layout_pane(first),
    }
}

fn split_actions(layout: &crate::model::Layout, actions: &mut Vec<SplitAction>) {
    let crate::model::Layout::Split {
        axis,
        ratio,
        first,
        second,
    } = layout
    else {
        return;
    };
    actions.push(SplitAction {
        anchor: first_layout_pane(first),
        pane: first_layout_pane(second),
        axis: *axis,
        first_ratio: *ratio,
    });
    split_actions(first, actions);
    split_actions(second, actions);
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
        MuxCommand::Clone {
            session,
            label,
            json,
        } => {
            let Response::CreatedSession(created) = client
                .request(Request::CloneSession {
                    target: session,
                    label,
                })
                .await?
            else {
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
        MuxCommand::Workspace { command } => workspace_command(&client, command).await?,
        MuxCommand::Server { command } => server_command(&client, &root, command).await?,
    }
    Ok(())
}

async fn workspace_command(client: &Arc<MuxClient>, command: WorkspaceCommand) -> Result<()> {
    match command {
        WorkspaceCommand::Export { session, output } => {
            let workspace = export_workspace(client, session).await?;
            let text = format!("{}\n", serde_json::to_string_pretty(&workspace)?);
            if let Some(output) = output {
                std::fs::write(&output, text)?;
            } else {
                print!("{text}");
            }
        }
        WorkspaceCommand::Import { file, label_prefix } => {
            let text = std::fs::read_to_string(&file)?;
            let workspace: WorkspaceExport = serde_json::from_str(&text)?;
            for session in import_workspace(client, workspace, label_prefix).await? {
                println!("{session}");
            }
        }
    }
    Ok(())
}

async fn export_workspace(client: &MuxClient, session: Option<String>) -> Result<WorkspaceExport> {
    let targets = if let Some(session) = session {
        vec![session]
    } else {
        let Response::Sessions(sessions) = client.request(Request::ListSessions).await? else {
            bail!("unexpected mux response");
        };
        sessions
            .into_iter()
            .map(|session| session.id.to_string())
            .collect()
    };
    let mut exported = Vec::new();
    for target in targets {
        let Response::Session(inspection) =
            client.request(Request::InspectSession { target }).await?
        else {
            bail!("unexpected mux response");
        };
        let pane_by_id: HashMap<_, _> = inspection
            .panes
            .iter()
            .map(|pane| (pane.id.as_str().to_owned(), pane))
            .collect();
        let mut windows = Vec::new();
        for window in inspection.windows {
            let layout = window
                .layout
                .clone()
                .ok_or_else(|| eyre!("mux server did not report window layouts"))?;
            let panes = layout
                .pane_ids()
                .into_iter()
                .map(|pane| {
                    let info = pane_by_id
                        .get(pane.as_str())
                        .ok_or_else(|| eyre!("pane metadata is missing"))?;
                    let launch = info.launch.clone().unwrap_or(crate::model::PaneLaunch {
                        argv: info.command.clone(),
                        cwd: info.cwd.clone(),
                        keep_open: false,
                        shell: None,
                        shell_none: true,
                        interactive: false,
                        env: Vec::new(),
                        label: info.label.clone(),
                    });
                    Ok(WorkspacePane {
                        id: pane.clone(),
                        launch,
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            windows.push(WorkspaceWindow {
                label: window.label,
                active: window.active,
                focused_pane: window.focused_pane,
                layout,
                panes,
            });
        }
        exported.push(WorkspaceSession {
            label: inspection.session.label,
            windows,
        });
    }
    Ok(WorkspaceExport {
        version: 1,
        exported_at: chrono::Utc::now().to_rfc3339(),
        sessions: exported,
    })
}

async fn import_workspace(
    client: &MuxClient,
    workspace: WorkspaceExport,
    label_prefix: Option<String>,
) -> Result<Vec<crate::model::SessionId>> {
    if workspace.version != 1 {
        bail!("unsupported workspace version {}", workspace.version);
    }
    let mut created_sessions = Vec::new();
    for session in workspace.sessions {
        let Some((first_window, remaining_windows)) = session.windows.split_first() else {
            continue;
        };
        let label = match (&label_prefix, &session.label) {
            (Some(prefix), Some(label)) => Some(format!("{prefix}{label}")),
            (Some(prefix), None) => Some(prefix.trim_end().to_owned()),
            (None, label) => label.clone(),
        };
        let mut pane_map = HashMap::new();
        let mut pane_specs = HashMap::new();
        for window in session.windows.iter() {
            for pane in &window.panes {
                pane_specs.insert(pane.id.as_str().to_owned(), pane.clone());
            }
        }
        let first = first_layout_pane(&first_window.layout);
        let first_spec = pane_specs
            .get(first.as_str())
            .ok_or_else(|| eyre!("workspace is missing the first pane launch command"))?;
        let Response::CreatedSession(created) = client
            .request(Request::NewSession {
                label,
                window_label: first_window.label.clone(),
                spawn: first_spec.spawn(),
            })
            .await?
        else {
            bail!("unexpected mux response")
        };
        let session_id = created.session_id.clone();
        let session_target = session_id.to_string();
        pane_map.insert(
            first.as_str().to_owned(),
            created.pane_ids[0].as_str().to_owned(),
        );
        import_window(
            client,
            &session_target,
            first_window,
            &mut pane_map,
            &pane_specs,
        )
        .await?;
        for window in remaining_windows {
            let first = first_layout_pane(&window.layout);
            let spec = pane_specs
                .get(first.as_str())
                .ok_or_else(|| eyre!("workspace is missing a pane launch command"))?;
            let Response::CreatedPane(created_pane) = client
                .request(Request::CreatePane {
                    session: Some(session_target.clone()),
                    window: None,
                    anchor: None,
                    direction: None,
                    ratio: 50,
                    new_window: true,
                    focus: window.active,
                    spawn: spec.spawn(),
                })
                .await?
            else {
                bail!("unexpected mux response")
            };
            pane_map.insert(
                first.as_str().to_owned(),
                created_pane.pane_ids[0].as_str().to_owned(),
            );
            import_window(client, &session_target, window, &mut pane_map, &pane_specs).await?;
        }
        for window in session.windows.iter() {
            if window.active
                && let Some(focused) = &window.focused_pane
                && let Some(target) = pane_map.get(focused.as_str())
            {
                client
                    .request(Request::Focus {
                        session: Some(session_target.clone()),
                        target: target.clone(),
                    })
                    .await?;
            }
        }
        created_sessions.push(session_id);
    }
    Ok(created_sessions)
}

async fn import_window(
    client: &MuxClient,
    session: &str,
    window: &WorkspaceWindow,
    pane_map: &mut HashMap<String, String>,
    pane_specs: &HashMap<String, WorkspacePane>,
) -> Result<()> {
    let mut actions = Vec::new();
    split_actions(&window.layout, &mut actions);
    for action in actions {
        if pane_map.contains_key(action.pane.as_str()) {
            continue;
        }
        let anchor = pane_map
            .get(action.anchor.as_str())
            .ok_or_else(|| eyre!("workspace split anchor was not imported"))?
            .clone();
        let spec = pane_specs
            .get(action.pane.as_str())
            .ok_or_else(|| eyre!("workspace is missing a split pane launch command"))?;
        let direction = match action.axis {
            crate::model::SplitAxis::Horizontal => SplitDirection::Right,
            crate::model::SplitAxis::Vertical => SplitDirection::Below,
        };
        let Response::CreatedPane(created) = client
            .request(Request::CreatePane {
                session: Some(session.to_owned()),
                window: None,
                anchor: Some(anchor),
                direction: Some(direction),
                ratio: 100_u8.saturating_sub(action.first_ratio).clamp(1, 99),
                new_window: false,
                focus: false,
                spawn: spec.spawn(),
            })
            .await?
        else {
            bail!("unexpected mux response")
        };
        pane_map.insert(
            action.pane.as_str().to_owned(),
            created.pane_ids[0].as_str().to_owned(),
        );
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

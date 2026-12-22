use crate::attach;
use crate::client::MuxClient;
use crate::model::{
    CaptureFormat, PaneActivity, PaneStatus, ProgramState, SplitDirection, WindowLayoutPreset,
};
use crate::server::{
    ListenOptions, NodeOptions, ResizePolicy, read_server_file,
    run_server_with_node_and_event_journal, start_detached_with_listen,
    start_detached_with_node_and_event_journal,
};
#[cfg(unix)]
use crate::server::{server_executable, server_executable_is_companion};
use crate::wire::{MAX_CLIPBOARD_BYTES, Request, Response, SessionViewportMode, SpawnRequest};
use base64::Engine as _;
use clap::{Args, Subcommand, ValueEnum};
use eyre::{Context as _, Result, bail, eyre};
use serde_json::json;
use std::io::{Read as _, Write as _};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::AsyncWriteExt as _;

#[derive(Clone, Debug, Default, Args)]
pub struct ConnectionArgs {
    #[arg(
        long,
        value_name = "tcp://host:port",
        help = "Connect to a remote multiplexor server"
    )]
    pub server: Option<String>,
    #[arg(long, value_name = "TOKEN", help = "Remote multiplexor server token")]
    pub token: Option<String>,
    #[arg(
        long,
        value_name = "NAME",
        conflicts_with_all = ["server", "token"],
        help = "Use a named remote host from `hyperlattice hosts`"
    )]
    pub host: Option<String>,
}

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
    #[command(about = "Inspect a multiplexor session's windows and panes")]
    Inspect {
        session: String,
        #[arg(
            long,
            requires = "json",
            help = "Return only changes after this inspection revision"
        )]
        since_revision: Option<u64>,
        #[arg(long)]
        json: bool,
    },
    #[command(visible_alias = "list", about = "List multiplexor sessions")]
    Ls {
        #[arg(long)]
        json: bool,
        #[arg(
            long,
            requires = "json",
            help = "Return only changes after this session-list revision"
        )]
        since_revision: Option<u64>,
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
    Attach { session: Option<String> },
    #[command(about = "Type exact bytes into a multiplexor pane")]
    Send {
        text: Option<String>,
        #[arg(long, help = "Append Enter to the input in the same atomic write")]
        enter: bool,
        #[arg(long, short)]
        block: Option<String>,
        #[arg(long, short)]
        session: Option<String>,
        #[arg(long, short)]
        window: Option<String>,
    },
    #[command(about = "Send the same input to every running pane")]
    Broadcast {
        text: Option<String>,
        #[arg(long, short)]
        session: Option<String>,
        #[arg(long, help = "Broadcast across every multiplexor session")]
        all: bool,
        #[arg(long, help = "Do not append a newline when one is missing")]
        no_enter: bool,
    },
    #[command(about = "Swap the positions of two panes")]
    Swap { first: String, second: String },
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
    #[command(about = "Print a pane process's current working directory")]
    Cwd {
        target: Option<String>,
        #[arg(long, short)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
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
        #[arg(long, help = "Return no payload when the pane revision is unchanged")]
        since_revision: Option<String>,
        #[arg(long, help = "Capture only the last N rows")]
        lines: Option<usize>,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Copy text or standard input into the shared multiplexor clipboard")]
    Copy {
        text: Option<String>,
        #[arg(
            long,
            default_value = "c",
            help = "Clipboard selection: c, p, q, s, or 0-7"
        )]
        selection: String,
        #[arg(long, help = "Clear the shared clipboard instead of copying")]
        clear: bool,
    },
    #[command(about = "Print the shared multiplexor clipboard or paste it into a pane")]
    Paste {
        #[arg(
            long,
            default_value = "c",
            help = "Clipboard selection: c, p, q, s, or 0-7"
        )]
        selection: String,
        #[arg(long, short)]
        block: Option<String>,
        #[arg(long, short)]
        session: Option<String>,
        #[arg(long, help = "Type the clipboard into the target pane")]
        send: bool,
        #[arg(
            long,
            requires = "json",
            help = "Return only changes after this clipboard revision"
        )]
        since_revision: Option<u64>,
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
    #[command(about = "Rename a multiplexor session, window, or pane")]
    Rename {
        target: String,
        label: Option<String>,
        #[arg(long, short)]
        session: Option<String>,
        #[arg(long, value_enum, help = "Resolve target only as this object type")]
        kind: Option<CliRenameKind>,
        #[arg(long, help = "Clear the target label")]
        clear: bool,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Stream multiplexor events")]
    Events {
        #[arg(long, short)]
        session: Option<String>,
        #[arg(long)]
        pane: Option<String>,
        #[arg(long)]
        window: Option<String>,
        #[arg(long)]
        all: bool,
        #[arg(
            long = "kind",
            value_name = "KIND",
            help = "Event kind or prefix* to include; repeatable"
        )]
        kinds: Vec<String>,
        #[arg(
            long,
            value_name = "SEQ",
            value_parser = parse_since_seq,
            help = "Replay journal events after SEQ, or start at the live tail with 'latest'"
        )]
        since_seq: Option<u64>,
        #[arg(
            long,
            value_name = "PATH",
            help = "Persist the event cursor in PATH across command restarts"
        )]
        cursor_file: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Manage server-side event automations")]
    Automation {
        #[command(subcommand)]
        command: AutomationCommand,
    },
    #[command(about = "Wait for a multiplexor event")]
    WaitEvent {
        kind: String,
        #[arg(long, short)]
        session: Option<String>,
        #[arg(long)]
        pane: Option<String>,
        #[arg(long)]
        window: Option<String>,
        #[arg(long)]
        all: bool,
        #[arg(
            long,
            value_name = "SEQ",
            value_parser = parse_since_seq,
            help = "Replay journal events after SEQ, or start at the live tail with 'latest'"
        )]
        since_seq: Option<u64>,
        #[arg(
            long,
            value_name = "PATH",
            help = "Persist the event cursor in PATH across command restarts"
        )]
        cursor_file: Option<PathBuf>,
        #[arg(
            long,
            value_name = "DURATION",
            help = "Give up after a duration such as 10s or 5m"
        )]
        timeout: Option<String>,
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
    #[command(about = "Arrange a window's panes with an even layout preset")]
    Layout {
        preset: CliLayoutPreset,
        #[arg(long, short)]
        session: Option<String>,
        #[arg(long, short)]
        window: Option<String>,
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
    #[command(about = "Show or pin the shared terminal size for a mux session")]
    Viewport {
        session: String,
        #[arg(long, requires = "cols", conflicts_with = "follow_client")]
        rows: Option<u16>,
        #[arg(long, requires = "rows", conflicts_with = "follow_client")]
        cols: Option<u16>,
        #[arg(
            long,
            help = "Let future attach and resize events set the shared size again"
        )]
        follow_client: bool,
        #[arg(long)]
        json: bool,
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
    #[command(about = "Start, name, prompt, and wait on coding agents in panes")]
    Agent {
        #[command(subcommand)]
        command: crate::agents::AgentCommand,
    },
    #[command(about = "Measure mux server round-trip latency")]
    Ping {
        #[arg(long, short, default_value_t = 1)]
        count: usize,
        #[arg(long)]
        json: bool,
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
    #[arg(
        long,
        help = "Restart this command when the mux server restores the session"
    )]
    pub resume: bool,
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
    #[arg(long, help = "Override this pane's scrollback row limit")]
    pub scrollback: Option<usize>,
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
            resume: self.resume,
            shell: self.shell.clone().filter(|shell| shell != "none"),
            shell_none: self.shell_none.as_deref() == Some("none")
                || self.shell.as_deref() == Some("none"),
            interactive: self.interactive,
            env: self.env.clone(),
            label: self.pane_label.clone(),
            scrollback: self.scrollback,
            rows: None,
            cols: None,
            stream_output: false,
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

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum CliRenameKind {
    Session,
    Window,
    Pane,
}

impl CliRenameKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Window => "window",
            Self::Pane => "pane",
        }
    }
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

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum CliLayoutPreset {
    EvenColumns,
    EvenRows,
}

impl From<CliLayoutPreset> for crate::model::LayoutPreset {
    fn from(value: CliLayoutPreset) -> Self {
        match value {
            CliLayoutPreset::EvenColumns => Self::EvenColumns,
            CliLayoutPreset::EvenRows => Self::EvenRows,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum AutomationCommand {
    #[command(about = "Run a command whenever a matching multiplexor event occurs")]
    Add {
        name: String,
        #[arg(long, short)]
        event: String,
        #[arg(long, short)]
        session: Option<String>,
        #[arg(long, help = "Remove the automation after its first match")]
        once: bool,
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "COMMAND"
        )]
        command: Vec<String>,
    },
    #[command(visible_alias = "list", about = "List server-side automations")]
    Ls {
        #[arg(
            long,
            requires = "json",
            help = "Return only changes after this automation-list revision"
        )]
        since_revision: Option<u64>,
        #[arg(long)]
        json: bool,
    },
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
        #[arg(
            long,
            requires = "json",
            help = "Return only changes after this window-list revision"
        )]
        since_revision: Option<u64>,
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
    #[command(about = "Rearrange a window's live panes with a preset layout")]
    Layout {
        preset: WindowLayoutPreset,
        target: Option<String>,
        #[arg(long, short)]
        session: Option<String>,
        #[arg(
            long,
            default_value_t = 60,
            help = "Percentage occupied by the main pane"
        )]
        main_ratio: u8,
    },
    #[command(about = "Move a window to a one-based position in its session")]
    Move {
        target: String,
        position: usize,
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
        #[arg(
            long,
            requires = "json",
            help = "Return only changes after this pane-list revision"
        )]
        since_revision: Option<u64>,
        #[arg(long)]
        json: bool,
    },
    Inspect {
        target: String,
        #[arg(long, short)]
        session: Option<String>,
        #[arg(
            long,
            requires = "json",
            help = "Return only changes after this pane revision"
        )]
        since_revision: Option<u64>,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "List compact structured status for every pane")]
    Status {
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
    #[command(about = "Move a live pane to another window or session")]
    Move {
        target: String,
        #[arg(long, help = "Target session; defaults to the pane's current session")]
        to_session: Option<String>,
        #[arg(long, help = "Target window in the target session")]
        to_window: Option<String>,
        #[arg(long, default_value = "right")]
        split: SplitDirection,
        #[arg(long, default_value_t = 50)]
        ratio: u8,
        #[arg(long, help = "Place the pane in a new window instead of splitting")]
        new_window: bool,
        #[arg(long, default_value_t = true, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        focus: bool,
        #[arg(long)]
        json: bool,
    },
    Lock {
        target: Option<String>,
        #[arg(long, short)]
        session: Option<String>,
    },
    Unlock {
        target: Option<String>,
        #[arg(long, short)]
        session: Option<String>,
    },
    #[command(about = "Type text into a pane without pressing Enter")]
    SendText { pane: String, text: String },
    #[command(about = "Submit a command line followed by Enter to an existing pane")]
    Run { pane: String, command: String },
    #[command(about = "Wait until a line of a pane's recent output contains a literal text")]
    WaitOutput {
        pane: String,
        #[arg(long = "match", value_name = "TEXT")]
        text: String,
        #[arg(long, help = "Search the last N lines, default 80")]
        lines: Option<usize>,
        #[arg(long, value_name = "MS")]
        timeout: Option<u64>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ServerCommand {
    Run {
        #[arg(long, hide = true)]
        root: Option<PathBuf>,
        #[arg(long, default_value_t = crate::model::DEFAULT_SCROLLBACK)]
        scrollback: usize,
        #[arg(long, default_value_t = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))]
        host: IpAddr,
        #[arg(long, default_value_t = 0)]
        port: u16,
        #[arg(long, value_parser = crate::journal::parse_nonzero_usize, default_value_t = crate::journal::EVENT_JOURNAL_CAPACITY)]
        event_journal_events: usize,
        #[arg(long, value_parser = crate::journal::parse_byte_size, default_value = "16MiB")]
        event_journal_bytes: usize,
        #[arg(
            long,
            help = "Allow Tailscale peers on this tailnet to authenticate with whois instead of a token"
        )]
        tailscale_auth: bool,
        #[arg(
            long,
            value_enum,
            default_value_t = ResizePolicy::ActiveClient,
            help = "How competing attached clients resize shared panes"
        )]
        resize_policy: ResizePolicy,
        #[arg(long, help = "Human-friendly name advertised by this mux node")]
        node_name: Option<String>,
        #[arg(long, help = "Capability tag advertised by this mux node; repeatable")]
        node_tag: Vec<String>,
    },
    Start {
        #[arg(long, default_value_t = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))]
        host: IpAddr,
        #[arg(long, default_value_t = 0)]
        port: u16,
        #[arg(long, value_parser = crate::journal::parse_nonzero_usize, default_value_t = crate::journal::EVENT_JOURNAL_CAPACITY)]
        event_journal_events: usize,
        #[arg(long, value_parser = crate::journal::parse_byte_size, default_value = "16MiB")]
        event_journal_bytes: usize,
        #[arg(
            long,
            help = "Allow Tailscale peers on this tailnet to authenticate with whois instead of a token"
        )]
        tailscale_auth: bool,
        #[arg(
            long,
            value_enum,
            default_value_t = ResizePolicy::ActiveClient,
            help = "How competing attached clients resize shared panes"
        )]
        resize_policy: ResizePolicy,
        #[arg(long, help = "Human-friendly name advertised by this mux node")]
        node_name: Option<String>,
        #[arg(long, help = "Capability tag advertised by this mux node; repeatable")]
        node_tag: Vec<String>,
    },
    Status {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Print the endpoint and token needed by remote clients")]
    ConnectInfo {
        #[arg(long)]
        json: bool,
    },
    #[command(
        hide = true,
        about = "Bridge stdio to the local mux server for SSH clients"
    )]
    StdioProxy {
        #[arg(long, default_value_t = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))]
        host: IpAddr,
        #[arg(long, default_value_t = 0)]
        port: u16,
    },
    Stop,
}

async fn ensure_mux_server_with_listen(root: &Path, listen: ListenOptions) -> Result<()> {
    if let Some(file) = read_server_file(root)
        && MuxClient::connect(&file.endpoint, &file.token)
            .await
            .is_ok()
    {
        return Ok(());
    }
    start_detached_with_listen(root, listen).await?;
    for _ in 0..50 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        if let Some(file) = read_server_file(root)
            && MuxClient::connect(&file.endpoint, &file.token)
                .await
                .is_ok()
        {
            return Ok(());
        }
    }
    bail!("mux server did not start")
}

async fn run_mux_stdio_proxy(root: &Path, listen: ListenOptions) -> Result<()> {
    ensure_mux_server_with_listen(root, listen).await?;
    let file = read_server_file(root).ok_or_else(|| eyre!("mux server is not running"))?;
    let address = file
        .endpoint
        .strip_prefix("tcp://")
        .unwrap_or(file.endpoint.as_str());
    let server = tokio::net::TcpStream::connect(address).await?;
    let mut stdout = tokio::io::stdout();
    stdout
        .write_all(format!("HL_MUX_TOKEN {}\n", file.token).as_bytes())
        .await?;
    stdout.flush().await?;

    let mut stdin = tokio::io::stdin();
    let (mut server_reader, mut server_writer) = tokio::io::split(server);
    let client_to_server = async {
        tokio::io::copy(&mut stdin, &mut server_writer).await?;
        server_writer.shutdown().await
    };
    let server_to_client = tokio::io::copy(&mut server_reader, &mut stdout);
    tokio::select! {
        result = client_to_server => {
            result?;
        }
        result = server_to_client => {
            result?;
        }
    }
    Ok(())
}

pub async fn run_mux(root: PathBuf, command: MuxCommand, connection: ConnectionArgs) -> Result<()> {
    if let MuxCommand::Server {
        command:
            ServerCommand::Run {
                root: server_root,
                scrollback,
                host,
                port,
                event_journal_events,
                event_journal_bytes,
                tailscale_auth,
                resize_policy,
                node_name,
                node_tag,
            },
    } = command
    {
        let root = server_root.unwrap_or(root);
        let listen = ListenOptions {
            host,
            port,
            tailscale_auth,
            resize_policy,
        };
        let node = NodeOptions {
            name: node_name,
            tags: node_tag,
        };
        let event_journal = crate::journal::EventJournalOptions {
            capacity_events: event_journal_events,
            capacity_bytes: event_journal_bytes,
        };
        #[cfg(unix)]
        if server_executable_is_companion() {
            use std::os::unix::process::CommandExt as _;
            let mut command = std::process::Command::new(server_executable());
            command
                .arg("--root")
                .arg(&root)
                .arg("--scrollback")
                .arg(scrollback.to_string())
                .arg("--host")
                .arg(host.to_string())
                .arg("--port")
                .arg(port.to_string())
                .arg("--event-journal-events")
                .arg(event_journal.capacity_events.to_string())
                .arg("--event-journal-bytes")
                .arg(event_journal.capacity_bytes.to_string());
            if tailscale_auth {
                command.arg("--tailscale-auth");
            }
            command.arg("--resize-policy").arg(resize_policy.as_str());
            if let Some(name) = &node.name {
                command.arg("--node-name").arg(name);
            }
            for tag in &node.tags {
                command.arg("--node-tag").arg(tag);
            }
            let error = command.exec();
            return Err(error.into());
        }
        return run_server_with_node_and_event_journal(
            root,
            scrollback,
            listen,
            node,
            event_journal,
        )
        .await;
    }
    if let MuxCommand::Server {
        command:
            ServerCommand::Start {
                host,
                port,
                event_journal_events,
                event_journal_bytes,
                tailscale_auth,
                resize_policy,
                node_name,
                node_tag,
            },
    } = command
    {
        let node = NodeOptions {
            name: node_name,
            tags: node_tag,
        };
        let pid = start_detached_with_node_and_event_journal(
            &root,
            ListenOptions {
                host,
                port,
                tailscale_auth,
                resize_policy,
            },
            node,
            crate::journal::EventJournalOptions {
                capacity_events: event_journal_events,
                capacity_bytes: event_journal_bytes,
            },
        )
        .await?;
        eprintln!("started mux server pid {pid}");
        return Ok(());
    }
    if let MuxCommand::Server {
        command: ServerCommand::StdioProxy { host, port },
    } = command
    {
        return run_mux_stdio_proxy(
            &root,
            ListenOptions {
                host,
                port,
                ..ListenOptions::default()
            },
        )
        .await;
    }
    let autostart = !matches!(
        command,
        MuxCommand::Server {
            command: ServerCommand::Status { .. }
                | ServerCommand::ConnectInfo { .. }
                | ServerCommand::Stop
        }
    );
    let command = match command {
        MuxCommand::Agent { command } if command.is_local() => {
            return crate::agents::run_local_agent_command(&root, command);
        }
        command => command,
    };
    let client = Arc::new(connect_mux(&root, autostart, &connection).await?);
    let custom_scrollback = match &command {
        MuxCommand::New { spawn, .. } => spawn.scrollback.is_some(),
        MuxCommand::Run { pane, .. } | MuxCommand::Split { pane, .. } => {
            pane.spawn.scrollback.is_some()
        }
        MuxCommand::Window {
            command: WindowCommand::New { spawn, .. },
        } => spawn.scrollback.is_some(),
        _ => false,
    };
    if custom_scrollback {
        require_capability(&client, "pane_scrollback").await?;
    }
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
        MuxCommand::Inspect {
            session,
            since_revision,
            json,
        } => {
            if since_revision.is_some() {
                let Response::ServerStatus(status) = client.request(Request::ServerStatus).await?
                else {
                    bail!("unexpected mux response");
                };
                if !status
                    .capabilities
                    .iter()
                    .any(|capability| capability == "conditional_session_inspection")
                {
                    bail!("mux server does not support revisioned session inspection");
                }
            }
            let response = client
                .request(Request::InspectSession {
                    target: session,
                    since_revision,
                })
                .await?;
            if since_revision.is_some() {
                let Response::SessionInspection(result) = response else {
                    bail!("unexpected mux response");
                };
                println!("{}", serde_json::to_string_pretty(&result)?);
                return Ok(());
            }
            let Response::Session(inspection) = response else {
                bail!("unexpected mux response");
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&inspection)?);
            } else {
                println!(
                    "{}\t{} window(s)\t{} pane(s)",
                    inspection.session.label.unwrap_or_else(|| "-".into()),
                    inspection.session.windows,
                    inspection.session.panes
                );
                for window in inspection.windows {
                    println!(
                        "window\t{}\t{}\t{} pane(s)",
                        window.label.unwrap_or_else(|| "-".into()),
                        window.id.short(),
                        window.panes.len()
                    );
                }
                for pane in inspection.panes {
                    println!(
                        "pane\t{}\t{}\t{}",
                        pane.label.unwrap_or_else(|| "-".into()),
                        pane.id.short(),
                        pane.command.join(" ")
                    );
                }
            }
        }
        MuxCommand::Ls {
            json,
            since_revision,
            quiet,
            short,
        } => {
            if let Some(since_revision) = since_revision {
                let Response::ServerStatus(status) = client.request(Request::ServerStatus).await?
                else {
                    bail!("unexpected mux response");
                };
                if !status
                    .capabilities
                    .iter()
                    .any(|capability| capability == "conditional_session_lists")
                {
                    bail!("mux server does not support revisioned session lists");
                }
                let Response::SessionList(result) = client
                    .request(Request::ListSessionsConditional { since_revision })
                    .await?
                else {
                    bail!("unexpected mux response");
                };
                println!("{}", serde_json::to_string_pretty(&result)?);
                return Ok(());
            }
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
        MuxCommand::Attach { session } => {
            run_attach_command(&root, &connection, client, &session.unwrap_or_default()).await?
        }
        MuxCommand::Send {
            text,
            enter,
            block,
            session,
            window,
        } => {
            let _ = window;
            let mut bytes = match text {
                Some(text) => text.into_bytes(),
                None => {
                    let mut bytes = Vec::new();
                    std::io::stdin().read_to_end(&mut bytes)?;
                    bytes
                }
            };
            if enter {
                bytes.push(b'\r');
            }
            input(&client, block, session, &bytes).await?;
        }
        MuxCommand::Swap { first, second } => {
            client.request(Request::SwapPanes { first, second }).await?;
        }
        MuxCommand::Broadcast {
            text,
            session,
            all,
            no_enter,
        } => {
            broadcast(&client, text, session, all, no_enter).await?;
        }
        MuxCommand::SendKey {
            keys,
            block,
            session,
            window,
        } => {
            let _ = window;
            let mut bytes = Vec::new();
            for key in keys {
                bytes.extend(key_bytes(&key).ok_or_else(|| eyre!("unknown key: {key}"))?);
            }
            if !bytes.is_empty() {
                input(&client, block, session, &bytes).await?;
            }
        }
        MuxCommand::Cwd {
            target,
            session,
            json,
        } => {
            let Response::PaneCwd(cwd) = client
                .request(Request::PaneCwd {
                    pane: target,
                    session,
                })
                .await?
            else {
                bail!("unexpected mux response");
            };
            if json {
                println!("{}", serde_json::to_string(&cwd)?);
            } else {
                println!("{}", cwd.cwd);
            }
        }
        MuxCommand::Capture {
            block,
            session,
            window,
            format,
            trim,
            unwrap,
            since_revision,
            lines,
            json,
        } => {
            if lines.is_some() {
                require_capability(&client, "tail_capture").await?;
            }
            let Response::Capture(capture) = client
                .request(Request::Capture {
                    pane: block,
                    session,
                    window,
                    format: format.into(),
                    trim,
                    unwrap,
                    since_revision,
                    lines,
                })
                .await?
            else {
                bail!("unexpected mux response");
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&capture)?);
            } else {
                let bytes = capture
                    .decode_bytes()
                    .ok_or_else(|| eyre!("invalid capture encoding"))?;
                std::io::stdout().write_all(&bytes)?;
                std::io::stdout().flush()?;
            }
        }
        MuxCommand::Copy {
            text,
            selection,
            clear,
        } => {
            if clear {
                if text.is_some() {
                    bail!("pass either text or --clear, not both");
                }
                client.request(Request::ClearClipboard).await?;
            } else {
                let bytes = match text {
                    Some(text) => text.into_bytes(),
                    None => {
                        let mut bytes = Vec::new();
                        std::io::stdin()
                            .take((MAX_CLIPBOARD_BYTES + 1) as u64)
                            .read_to_end(&mut bytes)?;
                        bytes
                    }
                };
                if bytes.len() > MAX_CLIPBOARD_BYTES {
                    bail!("clipboard payload exceeds {MAX_CLIPBOARD_BYTES} bytes");
                }
                client
                    .request(Request::SetClipboard {
                        selection,
                        data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
                    })
                    .await?;
            }
        }
        MuxCommand::Paste {
            selection,
            block,
            session,
            send,
            since_revision,
            json,
        } => {
            if since_revision.is_some() {
                let Response::ServerStatus(status) = client.request(Request::ServerStatus).await?
                else {
                    bail!("unexpected mux response");
                };
                if !status
                    .capabilities
                    .iter()
                    .any(|capability| capability == "conditional_clipboard")
                {
                    bail!("mux server does not support revisioned clipboard polling");
                }
            }
            let response = client
                .request(Request::GetClipboard {
                    selection: Some(selection),
                    since_revision,
                })
                .await?;
            if since_revision.is_some() {
                let Response::ClipboardPoll(result) = response else {
                    bail!("unexpected mux response");
                };
                println!("{}", serde_json::to_string(&result)?);
                return Ok(());
            }
            let Response::Clipboard(contents) = response else {
                bail!("unexpected mux response");
            };
            if json {
                println!("{}", serde_json::to_string(&contents)?);
            } else {
                let bytes =
                    base64::engine::general_purpose::STANDARD.decode(contents.bytes_base64)?;
                if send {
                    input(&client, block, session, &bytes).await?;
                } else {
                    std::io::stdout().write_all(&bytes)?;
                    std::io::stdout().flush()?;
                }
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
        MuxCommand::Rename {
            target,
            label,
            session,
            kind,
            clear,
            json,
        } => {
            if clear == label.is_some() {
                bail!("pass exactly one label argument or --clear");
            }
            let Response::Renamed(renamed) = client
                .request(Request::Rename {
                    target,
                    session,
                    kind: kind.map(CliRenameKind::as_str).map(str::to_owned),
                    label: if clear { None } else { label },
                })
                .await?
            else {
                bail!("unexpected mux response");
            };
            if json {
                println!("{}", serde_json::to_string(&renamed)?);
            }
        }
        MuxCommand::Events {
            session,
            pane,
            window,
            all,
            kinds,
            since_seq,
            cursor_file,
            json,
        } => {
            if since_seq.is_some() || cursor_file.is_some() {
                require_capability(&client, "event_sync").await?;
            }
            run_events_command(
                &root,
                &connection,
                Arc::clone(&client),
                EventsCommandOptions {
                    session,
                    pane,
                    window,
                    all,
                    kinds,
                    since_seq,
                    cursor_file,
                    json,
                },
            )
            .await?;
        }
        MuxCommand::WaitEvent {
            kind,
            session,
            pane,
            window,
            all,
            since_seq,
            cursor_file,
            timeout,
            json,
        } => {
            if since_seq.is_some() || cursor_file.is_some() {
                require_capability(&client, "event_sync").await?;
            }
            let timeout_ms = timeout.as_deref().map(parse_duration_ms).transpose()?;
            let mut options = EventsCommandOptions {
                session,
                pane,
                window,
                all,
                kinds: vec![kind.clone()],
                since_seq,
                cursor_file,
                json,
            };
            resolve_latest_event_cursor(&client, &mut options).await?;
            let (mut cursor_store, mut cursor, mut journal_id) = event_cursor_state(&options)?;
            let mut _client = Arc::clone(&client);
            let (mut events, reset) = subscribe_event_stream(
                &_client,
                &options,
                &mut cursor,
                &mut cursor_store,
                &mut journal_id,
                options.since_seq.is_some(),
            )
            .await?;
            if reset {
                bail!("mux event journal changed since the requested cursor");
            }
            let wait = async {
                let mut cursor_flush = tokio::time::interval(std::time::Duration::from_millis(50));
                loop {
                    let event = tokio::select! {
                        event = events.recv() => event,
                        _ = cursor_flush.tick(), if cursor_store.is_some() => {
                            if let Some(store) = cursor_store.as_mut() {
                                store.flush()?;
                            }
                            continue;
                        }
                    };
                    let event = match event {
                        Ok(event) if event.kind == "mux_disconnected" => {
                            let reconnected = reconnect_event_stream(
                                &root,
                                &connection,
                                &options,
                                &mut cursor,
                                &mut cursor_store,
                                &mut journal_id,
                            )
                            .await?;
                            if reconnected.reset {
                                bail!("mux event journal changed since the requested cursor");
                            }
                            _client = reconnected.client;
                            events = reconnected.events;
                            continue;
                        }
                        Ok(event) => event,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_))
                        | Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            let reconnected = reconnect_event_stream(
                                &root,
                                &connection,
                                &options,
                                &mut cursor,
                                &mut cursor_store,
                                &mut journal_id,
                            )
                            .await?;
                            if reconnected.reset {
                                bail!("mux event journal changed since the requested cursor");
                            }
                            _client = reconnected.client;
                            events = reconnected.events;
                            continue;
                        }
                    };
                    let next_cursor = if event.sequence != 0 {
                        Some(event.sequence)
                    } else {
                        sync_latest_sequence(&event)
                    };
                    if event.kind == "sync_reset" {
                        bail!("mux event journal no longer retains the requested cursor");
                    }
                    let matched = event.kind == kind
                        && event_id_matches(
                            event.pane.as_ref().map(|id| id.as_str()),
                            options.pane.as_ref(),
                        )
                        && event_id_matches(
                            event.window.as_ref().map(|id| id.as_str()),
                            options.window.as_ref(),
                        );
                    if !matched {
                        record_event_cursor(&mut cursor, &mut cursor_store, next_cursor)?;
                        continue;
                    }
                    print_mux_event(&event, json)?;
                    record_event_cursor(&mut cursor, &mut cursor_store, next_cursor)?;
                    if let Some(store) = cursor_store.as_mut() {
                        store.flush()?;
                    }
                    return Ok(true);
                }
            };
            tokio::pin!(wait);
            let matched = if let Some(timeout_ms) = timeout_ms {
                match tokio::time::timeout(
                    std::time::Duration::from_millis(timeout_ms),
                    wait.as_mut(),
                )
                .await
                {
                    Ok(matched) => matched?,
                    Err(_) => false,
                }
            } else {
                wait.await?
            };
            if !matched {
                std::process::exit(1);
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
        MuxCommand::Layout {
            preset,
            session,
            window,
        } => {
            client
                .request(Request::ApplyLayout {
                    session,
                    window,
                    preset: preset.into(),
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
        MuxCommand::Viewport {
            session,
            rows,
            cols,
            follow_client,
            json,
        } => {
            let Response::ServerStatus(status) = client.request(Request::ServerStatus).await?
            else {
                bail!("unexpected mux response");
            };
            if !status
                .capabilities
                .iter()
                .any(|capability| capability == "session_viewport")
            {
                bail!("this mux server does not support session viewports; upgrade the server");
            }
            let request = match (rows, cols, follow_client) {
                (Some(rows), Some(cols), false) => Request::SetSessionViewport {
                    session,
                    mode: SessionViewportMode::Fixed { rows, cols },
                },
                (None, None, true) => Request::SetSessionViewport {
                    session,
                    mode: SessionViewportMode::FollowClient,
                },
                _ => Request::GetSessionViewport { session },
            };
            let Response::SessionViewport(viewport) = client.request(request).await? else {
                bail!("unexpected mux response");
            };
            if json {
                println!("{}", serde_json::to_string(&viewport)?);
            } else {
                let mode = if viewport.fixed {
                    "fixed"
                } else {
                    "follow client"
                };
                println!(
                    "{} columns × {} rows ({mode})",
                    viewport.cols, viewport.rows
                );
            }
        }
        MuxCommand::Window { command } => window_command(&client, command).await?,
        MuxCommand::Pane { command } => pane_command(&client, command).await?,
        MuxCommand::Ping { count, json } => {
            let mut samples = Vec::new();
            for _ in 0..count {
                let started = std::time::Instant::now();
                client.request(Request::Ping).await?;
                samples.push(started.elapsed().as_secs_f64() * 1000.0);
            }
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"latency_ms": samples}))?
                );
            } else {
                for sample in samples {
                    println!("mux server rtt: {sample:.3} ms");
                }
            }
        }
        MuxCommand::Agent { command } => {
            require_capability(&client, crate::wire::CAPABILITY_AGENTS).await?;
            if command.needs_detection() {
                require_capability(&client, crate::wire::CAPABILITY_AGENT_DETECTION).await?;
            }
            if command.needs_v2() {
                require_capability(&client, crate::wire::CAPABILITY_AGENTS_V2).await?;
            }
            crate::agents::run_agent_command(&client, command).await?;
        }
        MuxCommand::Server { command } => server_command(&client, &root, command).await?,
    }
    Ok(())
}

async fn connect_mux(
    root: &Path,
    autostart: bool,
    connection: &ConnectionArgs,
) -> Result<MuxClient> {
    let endpoint = connection
        .server
        .clone()
        .or_else(|| std::env::var("HYPERLATTICE_MUX_ENDPOINT").ok());
    let token = connection
        .token
        .clone()
        .or_else(|| std::env::var("HYPERLATTICE_MUX_TOKEN").ok());
    match (endpoint, token) {
        (Some(endpoint), Some(token)) => MuxClient::connect(&endpoint, &token).await,
        (Some(endpoint), None) if endpoint.starts_with("ssh://") => {
            if autostart {
                MuxClient::connect_ssh(&endpoint).await
            } else {
                MuxClient::connect_ssh_existing(&endpoint).await
            }
        }
        (None, None) => MuxClient::connect_root(root, autostart).await,
        _ => bail!(
            "TCP mux connections need both --server and --token, or HYPERLATTICE_MUX_ENDPOINT and HYPERLATTICE_MUX_TOKEN"
        ),
    }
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

async fn broadcast(
    client: &MuxClient,
    text: Option<String>,
    session: Option<String>,
    all: bool,
    no_enter: bool,
) -> Result<()> {
    if all && session.is_some() {
        bail!("choose only one of --all and --session");
    }
    if !all && session.is_none() {
        let Response::Sessions(sessions) = client.request(Request::ListSessions).await? else {
            bail!("unexpected mux response");
        };
        if sessions.len() != 1 {
            bail!("pass --session or --all when multiple sessions are present");
        }
    }
    let Response::Panes(panes) = client
        .request(Request::ListPanes {
            session: session.clone(),
            since_revision: None,
        })
        .await?
    else {
        bail!("unexpected mux response");
    };
    let panes: Vec<_> = panes
        .into_iter()
        .filter(|pane| matches!(pane.status, PaneStatus::Running))
        .collect();
    if let Some(text) = text {
        let mut bytes = text.into_bytes();
        if !no_enter && !bytes.ends_with(b"\n") {
            bytes.push(b'\n');
        }
        for pane in &panes {
            client.input(&pane.id, &bytes).await?;
        }
    } else {
        let mut input = std::io::stdin().lock();
        let mut chunk = [0; 16 * 1024];
        let mut saw_bytes = false;
        let mut ended_with_newline = false;
        loop {
            let count = input.read(&mut chunk)?;
            if count == 0 {
                break;
            }
            saw_bytes = true;
            ended_with_newline = chunk[count - 1] == b'\n';
            for pane in &panes {
                client.input(&pane.id, &chunk[..count]).await?;
            }
        }
        if !no_enter && (!saw_bytes || !ended_with_newline) {
            for pane in &panes {
                client.input(&pane.id, b"\n").await?;
            }
        }
    }
    println!("broadcast to {} panes", panes.len());
    Ok(())
}

const DIRECT_INPUT_MIN_BYTES: usize = 64 * 1024;

fn full_pane_id(value: &str) -> Option<crate::model::PaneId> {
    value.strip_prefix("pane:")?;
    value.parse().ok()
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
    if let Some(pane_id) = full_pane_id(&pane) {
        client.input(&pane_id, bytes).await?;
        return Ok(());
    }
    if bytes.len() >= DIRECT_INPUT_MIN_BYTES {
        let Response::Pane(info) = client
            .request(Request::InspectPane {
                target: pane,
                session,
                since_revision: None,
            })
            .await?
        else {
            bail!("unexpected mux response");
        };
        client.input(&info.id, bytes).await?;
        return Ok(());
    }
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
            since_revision: None,
        })
        .await?
    else {
        bail!("unexpected mux response");
    };
    if let Some(pane) = panes.first().map(|pane| pane.id.to_string()) {
        // The server already resolves an empty pane target to the focused pane;
        // this branch is retained for clarity but prefer the server's active window
        // when it is available through the window list.
        let Response::Windows(windows) = client
            .request(Request::ListWindows {
                session,
                since_revision: None,
            })
            .await?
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

pub(crate) fn key_bytes(key: &str) -> Option<Vec<u8>> {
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

fn event_id_matches(id: Option<&str>, target: Option<&String>) -> bool {
    target.is_none_or(|target| id.is_some_and(|id| id == target || id.ends_with(target.as_str())))
}

async fn reconnect_mux_client(
    root: PathBuf,
    connection: ConnectionArgs,
    attempts: Arc<std::sync::atomic::AtomicU64>,
) -> Result<MuxClient> {
    let mut backoff = std::time::Duration::from_millis(100);
    loop {
        if connection.server.is_none() && read_server_file(&root).is_none() {
            return Err(eyre!("mux server stopped"));
        }
        attempts.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match connect_mux(&root, false, &connection).await {
            Ok(client) => return Ok(client),
            Err(_) => {
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(std::time::Duration::from_secs(2));
            }
        }
    }
}

async fn run_attach_command(
    root: &Path,
    connection: &ConnectionArgs,
    initial_client: Arc<MuxClient>,
    session: &str,
) -> Result<()> {
    let reconnect: attach::MuxReconnect = {
        let root = root.to_path_buf();
        let connection = connection.clone();
        Arc::new(move |attempts| {
            Box::pin(reconnect_mux_client(
                root.clone(),
                connection.clone(),
                attempts,
            ))
        })
    };
    attach::attach_reconnecting(initial_client, session, reconnect).await
}

const EVENT_SEQUENCE_LATEST_REQUEST: u64 = u64::MAX;

struct EventsCommandOptions {
    session: Option<String>,
    pane: Option<String>,
    window: Option<String>,
    all: bool,
    kinds: Vec<String>,
    since_seq: Option<u64>,
    cursor_file: Option<PathBuf>,
    json: bool,
}

fn parse_since_seq(value: &str) -> Result<u64, String> {
    if value == "latest" {
        return Ok(EVENT_SEQUENCE_LATEST_REQUEST);
    }
    value
        .parse::<u64>()
        .map_err(|_| "event sequence must be a nonnegative integer or 'latest'".into())
}

async fn resolve_latest_event_cursor(
    client: &MuxClient,
    options: &mut EventsCommandOptions,
) -> Result<()> {
    if options.since_seq != Some(EVENT_SEQUENCE_LATEST_REQUEST) {
        return Ok(());
    }
    let Response::ServerStatus(status) = client.request(Request::ServerStatus).await? else {
        bail!("unexpected mux response");
    };
    let journal = status
        .event_journal
        .ok_or_else(|| eyre!("mux server does not report an event journal"))?;
    options.since_seq = Some(journal.latest_sequence);
    Ok(())
}

fn sync_notice(kind: &str, data: serde_json::Value) -> crate::model::Event {
    let mut event = crate::model::Event::new(kind);
    event.data = data;
    event
}

fn sync_latest_sequence(event: &crate::model::Event) -> Option<u64> {
    if !matches!(event.kind.as_str(), "sync_caught_up" | "sync_recovered") {
        return None;
    }
    event.data.get("latest_sequence")?.as_u64()
}

struct EventCursorStore {
    path: PathBuf,
    cursor: Option<u64>,
    journal_id: Option<String>,
    dirty: bool,
    flushed_once: bool,
    last_write: std::time::Instant,
}

impl EventCursorStore {
    fn open(path: PathBuf) -> Result<Self> {
        let (cursor, journal_id) = match std::fs::read_to_string(&path) {
            Ok(contents) => {
                let mut fields = contents.split_whitespace();
                let cursor = fields
                    .next()
                    .unwrap_or_default()
                    .parse::<u64>()
                    .with_context(|| format!("invalid mux event cursor in {}", path.display()))?;
                (Some(cursor), fields.next().map(str::to_string))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (None, None),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("could not read mux event cursor {}", path.display())
                });
            }
        };
        Ok(Self {
            path,
            cursor,
            journal_id,
            dirty: false,
            flushed_once: false,
            last_write: std::time::Instant::now(),
        })
    }

    fn set_journal(&mut self, journal_id: Option<String>, reset: bool) {
        if reset {
            self.cursor = Some(0);
            self.dirty = true;
        }
        if self.journal_id != journal_id {
            self.journal_id = journal_id;
            self.dirty = true;
        }
    }

    fn record(&mut self, sequence: u64) -> Result<()> {
        if self.cursor.is_some_and(|cursor| cursor >= sequence) {
            return Ok(());
        }
        self.cursor = Some(sequence);
        self.dirty = true;
        if !self.flushed_once || self.last_write.elapsed() >= std::time::Duration::from_millis(50) {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        if !self.dirty {
            return Ok(());
        }
        let Some(sequence) = self.cursor else {
            return Ok(());
        };
        let file_name = self
            .path
            .file_name()
            .ok_or_else(|| eyre!("mux event cursor path has no file name"))?;
        let temporary = self.path.with_file_name(format!(
            ".{}.{}.tmp",
            file_name.to_string_lossy(),
            std::process::id()
        ));
        let mut options = std::fs::OpenOptions::new();
        options.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary).map_err(|error| {
            eyre!(
                "could not write mux event cursor {}: {error}",
                temporary.display()
            )
        })?;
        let written = match &self.journal_id {
            Some(journal_id) => writeln!(file, "{sequence} {journal_id}"),
            None => writeln!(file, "{sequence}"),
        };
        written.map_err(|error| {
            eyre!(
                "could not write mux event cursor {}: {error}",
                temporary.display()
            )
        })?;
        std::fs::rename(&temporary, &self.path).map_err(|error| {
            eyre!(
                "could not replace mux event cursor {}: {error}",
                self.path.display()
            )
        })?;
        self.dirty = false;
        self.flushed_once = true;
        self.last_write = std::time::Instant::now();
        Ok(())
    }
}

impl Drop for EventCursorStore {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

fn event_cursor_state(
    options: &EventsCommandOptions,
) -> Result<(Option<EventCursorStore>, Option<u64>, Option<String>)> {
    let store = options
        .cursor_file
        .clone()
        .map(EventCursorStore::open)
        .transpose()?;
    let cursor = options
        .since_seq
        .or_else(|| store.as_ref().and_then(|store| store.cursor));
    let journal_id = match options.since_seq {
        Some(_) => None,
        None => store.as_ref().and_then(|store| store.journal_id.clone()),
    };
    Ok((store, cursor, journal_id))
}

fn record_event_cursor(
    cursor: &mut Option<u64>,
    store: &mut Option<EventCursorStore>,
    next_cursor: Option<u64>,
) -> Result<()> {
    if let Some(next_cursor) = next_cursor {
        *cursor = Some(next_cursor);
        if let Some(store) = store.as_mut() {
            store.record(next_cursor)?;
        }
    }
    Ok(())
}

async fn subscribe_event_stream(
    client: &MuxClient,
    options: &EventsCommandOptions,
    cursor: &mut Option<u64>,
    store: &mut Option<EventCursorStore>,
    known_journal_id: &mut Option<String>,
    adopt_journal: bool,
) -> Result<(tokio::sync::broadcast::Receiver<crate::model::Event>, bool)> {
    let Response::ServerStatus(status) = client.request(Request::ServerStatus).await? else {
        bail!("unexpected mux response");
    };
    let journal_id = status.event_journal.and_then(|journal| journal.journal_id);
    let reset = !adopt_journal
        && cursor.is_some_and(|cursor| cursor > 0)
        && known_journal_id
            .as_ref()
            .is_none_or(|known| journal_id.as_ref() != Some(known));
    if reset {
        *cursor = Some(0);
    }
    if let Some(store) = store.as_mut() {
        store.set_journal(journal_id.clone(), reset);
    }
    *known_journal_id = journal_id;
    let events = client.events();
    client
        .request(Request::SubscribeEvents {
            session: options.session.clone(),
            pane: options.pane.clone(),
            window: options.window.clone(),
            all: options.all,
            kinds: options.kinds.clone(),
            since_seq: *cursor,
        })
        .await?;
    Ok((events, reset))
}

struct ReconnectedEventStream {
    client: Arc<MuxClient>,
    reset: bool,
    events: tokio::sync::broadcast::Receiver<crate::model::Event>,
    attempts: u64,
    elapsed: std::time::Duration,
}

async fn reconnect_event_stream(
    root: &Path,
    connection: &ConnectionArgs,
    options: &EventsCommandOptions,
    cursor: &mut Option<u64>,
    store: &mut Option<EventCursorStore>,
    journal_id: &mut Option<String>,
) -> Result<ReconnectedEventStream> {
    let started = std::time::Instant::now();
    let mut attempts = 0_u64;
    let mut backoff = std::time::Duration::from_millis(100);
    loop {
        if connection.server.is_none() && read_server_file(root).is_none() {
            return Err(eyre!("mux server stopped"));
        }
        attempts += 1;
        match connect_mux(root, false, connection).await {
            Ok(reconnected) => {
                let client = Arc::new(reconnected);
                let (events, reset) =
                    subscribe_event_stream(&client, options, cursor, store, journal_id, false)
                        .await?;
                return Ok(ReconnectedEventStream {
                    client,
                    reset,
                    events,
                    attempts,
                    elapsed: started.elapsed(),
                });
            }
            Err(_) => {
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(std::time::Duration::from_secs(2));
            }
        }
    }
}

async fn run_events_command(
    root: &Path,
    connection: &ConnectionArgs,
    initial_client: Arc<MuxClient>,
    mut options: EventsCommandOptions,
) -> Result<()> {
    let mut _client = initial_client;
    resolve_latest_event_cursor(&_client, &mut options).await?;
    let (mut cursor_store, mut cursor, mut journal_id) = event_cursor_state(&options)?;
    let (mut events, reset) = subscribe_event_stream(
        &_client,
        &options,
        &mut cursor,
        &mut cursor_store,
        &mut journal_id,
        options.since_seq.is_some(),
    )
    .await?;
    if reset {
        print_journal_changed(options.json)?;
    }
    let mut cursor_flush = tokio::time::interval(std::time::Duration::from_millis(50));
    loop {
        let interruption = loop {
            let event = tokio::select! {
                event = events.recv() => event,
                _ = cursor_flush.tick(), if cursor_store.is_some() => {
                    if let Some(store) = cursor_store.as_mut() {
                        store.flush()?;
                    }
                    continue;
                }
            };
            let event = match event {
                Ok(event) => event,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => break "lagged",
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break "disconnected",
            };
            if event.kind == "mux_disconnected" {
                break "disconnected";
            }
            let next_cursor = if event.sequence != 0 {
                Some(event.sequence)
            } else {
                sync_latest_sequence(&event)
            };
            let filtered_out = !event.kind.starts_with("sync_")
                && (!event_id_matches(
                    event.pane.as_ref().map(|id| id.as_str()),
                    options.pane.as_ref(),
                ) || !event_id_matches(
                    event.window.as_ref().map(|id| id.as_str()),
                    options.window.as_ref(),
                ));
            if filtered_out {
                record_event_cursor(&mut cursor, &mut cursor_store, next_cursor)?;
                continue;
            }
            print_mux_event(&event, options.json)?;
            record_event_cursor(&mut cursor, &mut cursor_store, next_cursor)?;
        };
        print_mux_event(
            &sync_notice(
                "sync_reconnecting",
                json!({
                    "cursor": cursor,
                    "reason": interruption,
                }),
            ),
            options.json,
        )?;
        let reconnected = reconnect_event_stream(
            root,
            connection,
            &options,
            &mut cursor,
            &mut cursor_store,
            &mut journal_id,
        )
        .await?;
        if reconnected.reset {
            print_journal_changed(options.json)?;
        }
        _client = reconnected.client;
        events = reconnected.events;
        print_mux_event(
            &sync_notice(
                "sync_reconnected",
                json!({
                    "cursor": cursor,
                    "attempts": reconnected.attempts,
                    "elapsed_ms": reconnected.elapsed.as_millis(),
                }),
            ),
            options.json,
        )?;
    }
}

fn print_journal_changed(json: bool) -> Result<()> {
    print_mux_event(
        &sync_notice("sync_reset", json!({ "reason": "journal_changed" })),
        json,
    )
}

fn print_mux_event(event: &crate::model::Event, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string(event)?);
    } else {
        let sequence = if event.sequence == 0 {
            "-".to_string()
        } else {
            event.sequence.to_string()
        };
        let detail = if event.kind.starts_with("sync_") {
            match event.data.as_object() {
                Some(fields) if !fields.is_empty() => {
                    let fields = fields
                        .iter()
                        .map(|(key, value)| {
                            let value = value
                                .as_str()
                                .map(str::to_owned)
                                .unwrap_or_else(|| value.to_string());
                            format!("{key}={value}")
                        })
                        .collect::<Vec<_>>()
                        .join(" ");
                    format!("  {fields}")
                }
                _ => String::new(),
            }
        } else {
            String::new()
        };
        println!(
            "{}  seq={}  {}  {}  {}{}",
            event.at.format("%H:%M:%S"),
            sequence,
            event.kind,
            event.pane.as_ref().map(|id| id.short()).unwrap_or("-"),
            event.session.as_ref().map(|id| id.short()).unwrap_or("-"),
            detail
        );
    }
    use std::io::Write as _;
    std::io::stdout().flush()?;
    Ok(())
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
        AutomationCommand::Add {
            name,
            event,
            session,
            once,
            mut command,
        } => {
            if command.first().is_some_and(|arg| arg == "--") {
                command.remove(0);
            }
            if command.is_empty() {
                bail!("pass a command after the automation options");
            }
            let Response::Automation(automation) = client
                .request(Request::AutomationAdd {
                    name,
                    event,
                    session,
                    once,
                    command,
                })
                .await?
            else {
                bail!("unexpected mux response");
            };
            println!("{}", automation.id);
        }
        AutomationCommand::Ls {
            since_revision,
            json,
        } => {
            if let Some(since_revision) = since_revision {
                let Response::ServerStatus(status) = client.request(Request::ServerStatus).await?
                else {
                    bail!("unexpected mux response");
                };
                if !status
                    .capabilities
                    .iter()
                    .any(|capability| capability == "conditional_automation_lists")
                {
                    bail!("mux server does not support revisioned automation lists");
                }
                let Response::AutomationList(result) = client
                    .request(Request::AutomationListConditional { since_revision })
                    .await?
                else {
                    bail!("unexpected mux response");
                };
                println!("{}", serde_json::to_string_pretty(&result)?);
                return Ok(());
            }
            let Response::Automations(mut automations) =
                client.request(Request::AutomationList).await?
            else {
                bail!("unexpected mux response");
            };
            automations.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
            if json {
                println!("{}", serde_json::to_string_pretty(&automations)?);
            } else {
                println!("NAME\tID\tEVENT\tRUNS\tLAST\tCOMMAND");
                for automation in automations {
                    let last = automation
                        .last_error
                        .map(|error| format!("error: {error}"))
                        .or_else(|| automation.last_exit_status.map(|status| status.to_string()))
                        .unwrap_or_else(|| "-".into());
                    println!(
                        "{}\t{}\t{}\t{}\t{}\t{}",
                        automation.name,
                        automation.id,
                        automation.event,
                        automation.runs,
                        last,
                        automation.command.join(" ")
                    );
                }
            }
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
        WindowCommand::Ls {
            session,
            since_revision,
            json,
        } => {
            let response = client
                .request(Request::ListWindows {
                    session,
                    since_revision,
                })
                .await?;
            if since_revision.is_some() {
                let Response::WindowList(result) = response else {
                    bail!("unexpected mux response");
                };
                println!("{}", serde_json::to_string_pretty(&result)?);
                return Ok(());
            }
            let Response::Windows(windows) = response else {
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
                    since_revision: None,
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
        WindowCommand::Move {
            target,
            position,
            session,
        } => {
            client
                .request(Request::MoveWindow {
                    target,
                    session,
                    position,
                })
                .await?;
        }
        WindowCommand::Layout {
            target,
            preset,
            session,
            main_ratio,
        } => {
            client
                .request(Request::SetWindowLayout {
                    target,
                    session,
                    layout: preset,
                    main_ratio,
                })
                .await?;
        }
    }
    Ok(())
}

async fn pane_command(client: &Arc<MuxClient>, command: PaneCommand) -> Result<()> {
    match command {
        PaneCommand::Ls {
            session,
            since_revision,
            json,
        } => {
            let response = client
                .request(Request::ListPanes {
                    session,
                    since_revision,
                })
                .await?;
            if since_revision.is_some() {
                let Response::PaneList(result) = response else {
                    bail!("unexpected mux response");
                };
                println!("{}", serde_json::to_string_pretty(&result)?);
                return Ok(());
            }
            let Response::Panes(panes) = response else {
                bail!("unexpected mux response");
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&panes)?);
            } else {
                println!("ID\tLABEL\tSTATUS\tACTIVITY\tSIZE\tWINDOW");
                for pane in panes {
                    println!(
                        "{}\t{}\t{}\t{}\t{}x{}\t{}",
                        pane.id.short(),
                        pane.label.unwrap_or_else(|| "-".into()),
                        status_text(&pane.status),
                        activity_text(pane.activity),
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
            since_revision,
            json,
        } => {
            if since_revision.is_some() {
                let Response::ServerStatus(status) = client.request(Request::ServerStatus).await?
                else {
                    bail!("unexpected mux response");
                };
                if !status
                    .capabilities
                    .iter()
                    .any(|capability| capability == "conditional_pane_inspection")
                {
                    bail!("mux server does not support revisioned pane inspection");
                }
            }
            let response = client
                .request(Request::InspectPane {
                    target,
                    session,
                    since_revision,
                })
                .await?;
            if since_revision.is_some() {
                let Response::PaneInspection(result) = response else {
                    bail!("unexpected mux response");
                };
                println!("{}", serde_json::to_string_pretty(&result)?);
                return Ok(());
            }
            let Response::Pane(pane) = response else {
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
                println!("activity: {}", activity_text(pane.activity));
                if pane.program_records.is_empty() {
                    println!("program-status: -");
                } else {
                    for record in &pane.program_records {
                        let id = if record.id.is_empty() {
                            "root"
                        } else {
                            &record.id
                        };
                        println!(
                            "program-status: {} {} {}",
                            id,
                            program_state_text(record.state),
                            record.message.as_deref().unwrap_or("-")
                        );
                    }
                }
                println!(
                    "input: {}",
                    if pane.input_locked { "locked" } else { "open" }
                );
                println!("size: {}x{}", pane.cols, pane.rows);
                println!("output-bytes: {}", pane.output_bytes);
                println!("title: {}", pane.title.unwrap_or_else(|| "-".into()));
                println!("cwd: {}", pane.cwd.unwrap_or_else(|| "-".into()));
                println!("command: {}", pane.command.join(" "));
            }
        }
        PaneCommand::Status { session, json } => {
            require_capability(client, "pane_status_fanin").await?;
            let Response::PaneActivities(panes) = client
                .request(Request::ListPaneActivities { session })
                .await?
            else {
                bail!("unexpected mux response");
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&panes)?);
            } else {
                println!("ID\tSTATUS\tACTIVITY\tPROGRAMS\tWINDOW");
                for pane in panes {
                    println!(
                        "{}\t{}\t{}\t{}\t{}",
                        pane.id.short(),
                        status_text(&pane.status),
                        activity_text(pane.activity),
                        pane.program_records.len(),
                        pane.window
                            .map(|id| id.short().to_owned())
                            .unwrap_or_else(|| "-".into())
                    );
                }
            }
        }
        PaneCommand::Close { targets, session } => {
            client
                .request(Request::ClosePanes { targets, session })
                .await?;
        }
        PaneCommand::SendText { .. } | PaneCommand::Run { .. } | PaneCommand::WaitOutput { .. } => {
            require_capability(client, crate::wire::CAPABILITY_AGENTS_V2).await?;
            let request = match command {
                PaneCommand::SendText { pane, text } => {
                    crate::agents::AgentRequest::PaneSendText { pane, text }
                }
                PaneCommand::Run { pane, command } => {
                    crate::agents::AgentRequest::PaneRun { pane, command }
                }
                PaneCommand::WaitOutput {
                    pane,
                    text,
                    lines,
                    timeout,
                } => crate::agents::AgentRequest::PaneWaitOutput {
                    pane,
                    text,
                    lines,
                    timeout_ms: timeout,
                },
                _ => unreachable!(),
            };
            let reply = crate::agents::pane_request(client, request).await?;
            println!("{}", serde_json::to_string_pretty(&reply)?);
        }
        PaneCommand::Lock { target, session } => {
            client
                .request(Request::SetPaneInputLock {
                    pane: target,
                    session,
                    locked: true,
                })
                .await?;
        }
        PaneCommand::Unlock { target, session } => {
            client
                .request(Request::SetPaneInputLock {
                    pane: target,
                    session,
                    locked: false,
                })
                .await?;
        }
        PaneCommand::Move {
            target,
            to_session,
            to_window,
            split,
            ratio,
            new_window,
            focus,
            json,
        } => {
            let response = client
                .request(Request::MovePane {
                    pane: target,
                    session: to_session,
                    window: to_window,
                    direction: Some(split),
                    ratio,
                    new_window,
                    focus,
                })
                .await?;
            print_created(response, json)?;
        }
    }
    Ok(())
}

async fn require_capability(client: &Arc<MuxClient>, capability: &str) -> Result<()> {
    let supported = client
        .request(Request::ServerStatus)
        .await
        .ok()
        .and_then(|response| match response {
            Response::ServerStatus(status) => Some(status),
            _ => None,
        })
        .is_some_and(|status| {
            status
                .capabilities
                .iter()
                .any(|available| available == capability)
        });
    if !supported {
        bail!("mux server does not support {capability}; restart the mux server");
    }
    Ok(())
}

fn activity_text(activity: PaneActivity) -> &'static str {
    match activity {
        PaneActivity::Unknown => "unknown",
        PaneActivity::Running => "running",
        PaneActivity::Idle => "idle",
        PaneActivity::Working => "working",
        PaneActivity::WaitingForApproval => "waiting-for-approval",
        PaneActivity::WaitingForInput => "waiting-for-input",
        PaneActivity::Done => "done",
        PaneActivity::Error => "error",
        PaneActivity::Exited => "exited",
        PaneActivity::Closed => "closed",
    }
}

fn program_state_text(state: ProgramState) -> &'static str {
    match state {
        ProgramState::Idle => "idle",
        ProgramState::Working => "working",
        ProgramState::Done => "done",
        ProgramState::Blocked => "blocked",
        ProgramState::Error => "error",
    }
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

fn format_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

async fn server_command(
    client: &Arc<MuxClient>,
    root: &Path,
    command: ServerCommand,
) -> Result<()> {
    match command {
        ServerCommand::Run { .. }
        | ServerCommand::Start { .. }
        | ServerCommand::StdioProxy { .. } => {
            unreachable!()
        }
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
                        if let Some(node) = &status.node {
                            println!("node: {} ({})", node.name, node.id.short());
                            println!("platform: {} {}", node.os, node.arch);
                            if !node.tags.is_empty() {
                                println!("tags: {}", node.tags.join(","));
                            }
                        }
                        println!("sessions: {}", status.sessions);
                        println!("panes: {}", status.panes);
                        if let Some(bytes) = status.memory_bytes {
                            println!("memory: {}", format_size(bytes));
                        }
                        if let Some(journal) = status.event_journal {
                            let mut health = Vec::new();
                            if journal.sync_resets != 0 {
                                health.push(format!("{} sync resets", journal.sync_resets));
                            }
                            if journal.durable_write_errors != 0 {
                                health.push(format!(
                                    "{} journal write errors",
                                    journal.durable_write_errors
                                ));
                            }
                            if journal.compactions != 0 {
                                health.push(format!("{} compactions", journal.compactions));
                            }
                            let health = if health.is_empty() {
                                String::new()
                            } else {
                                format!("; {}", health.join(", "))
                            };
                            println!(
                                "event-journal: seq {}..{} ({} events, {}{}, cap {} events/{}){}",
                                journal.oldest_sequence,
                                journal.latest_sequence,
                                journal.retained_events,
                                format_size(journal.retained_bytes as u64),
                                if journal.durable { ", durable" } else { "" },
                                journal.capacity_events,
                                format_size(journal.capacity_bytes as u64),
                                health,
                            );
                        }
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
        ServerCommand::ConnectInfo { json } => {
            let file = read_server_file(root).ok_or_else(|| eyre!("mux server is not running"))?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "endpoint": file.endpoint,
                        "token": file.token,
                        "pid": file.pid,
                        "version": file.version,
                        "started": file.started,
                    }))?
                );
            } else {
                println!("endpoint: {}", file.endpoint);
                println!("token: {}", file.token);
            }
        }
        ServerCommand::Stop => {
            client.request(Request::ServerStop).await?;
            println!("mux server stopping");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::run_server;
    use crate::wire::SpawnRequest;
    use std::time::{Duration, Instant};

    #[test]
    fn since_seq_accepts_numbers_and_latest() {
        assert_eq!(parse_since_seq("0"), Ok(0));
        assert_eq!(parse_since_seq("42"), Ok(42));
        assert_eq!(parse_since_seq("latest"), Ok(EVENT_SEQUENCE_LATEST_REQUEST));
        assert!(parse_since_seq("-1").is_err());
        assert!(parse_since_seq("next").is_err());
    }

    #[test]
    fn event_cursor_store_round_trips_without_moving_backwards() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("events.cursor");
        let mut store = EventCursorStore::open(path.clone()).unwrap();
        assert_eq!(store.cursor, None);
        store.record(7).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "7\n");
        store.record(5).unwrap();
        store.record(8).unwrap();
        store.flush().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "8\n");
        let reopened = EventCursorStore::open(path).unwrap();
        assert_eq!(reopened.cursor, Some(8));
    }

    #[test]
    fn event_cursor_store_keeps_the_journal_id_and_reads_old_files() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("events.cursor");
        std::fs::write(&path, "4\n").unwrap();
        let mut store = EventCursorStore::open(path.clone()).unwrap();
        assert_eq!(store.cursor, Some(4));
        assert_eq!(store.journal_id, None);
        store.set_journal(Some("abc".into()), false);
        store.flush().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "4 abc\n");
        let reopened = EventCursorStore::open(path).unwrap();
        assert_eq!(reopened.cursor, Some(4));
        assert_eq!(reopened.journal_id.as_deref(), Some("abc"));
    }

    #[tokio::test]
    async fn changed_journal_id_resets_the_event_cursor() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        tokio::spawn(run_server(root.clone(), 100));
        let deadline = Instant::now() + Duration::from_secs(5);
        let client = loop {
            if let Ok(client) = MuxClient::connect_root(&root, false).await {
                break client;
            }
            assert!(Instant::now() < deadline, "server did not start");
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let options = EventsCommandOptions {
            session: None,
            pane: None,
            window: None,
            all: false,
            kinds: Vec::new(),
            since_seq: None,
            cursor_file: None,
            json: true,
        };
        let mut store = None;
        let mut cursor = Some(5);
        let mut journal_id = Some("other".to_string());
        let (_, reset) = subscribe_event_stream(
            &client,
            &options,
            &mut cursor,
            &mut store,
            &mut journal_id,
            false,
        )
        .await
        .unwrap();
        assert!(reset);
        assert_eq!(cursor, Some(0));
        assert_ne!(journal_id.as_deref(), Some("other"));
        assert!(journal_id.is_some());

        cursor = Some(5);
        let (_, reset) = subscribe_event_stream(
            &client,
            &options,
            &mut cursor,
            &mut store,
            &mut journal_id,
            false,
        )
        .await
        .unwrap();
        assert!(!reset);
        assert_eq!(cursor, Some(5));

        journal_id = None;
        let (_, reset) = subscribe_event_stream(
            &client,
            &options,
            &mut cursor,
            &mut store,
            &mut journal_id,
            false,
        )
        .await
        .unwrap();
        assert!(reset);
    }

    #[tokio::test]
    async fn latest_event_cursor_resolves_to_the_journal_tail() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        tokio::spawn(run_server(root.clone(), 100));
        let deadline = Instant::now() + Duration::from_secs(5);
        let client = loop {
            if let Ok(client) = MuxClient::connect_root(&root, false).await {
                break client;
            }
            assert!(Instant::now() < deadline, "server did not start");
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        client
            .request(Request::NewSession {
                label: Some("latest-cursor".into()),
                window_label: None,
                spawn: SpawnRequest {
                    argv: vec![if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into()],
                    cwd: None,
                    keep_open: false,
                    resume: false,
                    shell: None,
                    shell_none: true,
                    interactive: false,
                    env: Vec::new(),
                    label: None,
                    scrollback: None,
                    rows: None,
                    cols: None,
                    stream_output: false,
                },
            })
            .await
            .unwrap();
        let mut options = EventsCommandOptions {
            session: None,
            pane: None,
            window: None,
            all: false,
            kinds: Vec::new(),
            since_seq: Some(EVENT_SEQUENCE_LATEST_REQUEST),
            cursor_file: None,
            json: true,
        };
        resolve_latest_event_cursor(&client, &mut options)
            .await
            .unwrap();
        let cursor = options.since_seq.unwrap();
        assert!(cursor > 0);
        assert!(cursor < EVENT_SEQUENCE_LATEST_REQUEST);
        client
            .request(Request::Rename {
                target: "latest-cursor".into(),
                session: None,
                kind: Some("session".into()),
                label: Some("latest-cursor-renamed".into()),
            })
            .await
            .unwrap();

        let mut events = client.events();
        client
            .request(Request::SubscribeEvents {
                session: None,
                pane: None,
                window: None,
                all: false,
                kinds: Vec::new(),
                since_seq: Some(cursor),
            })
            .await
            .unwrap();
        let mut replayed_sequences = Vec::new();
        loop {
            let event = tokio::time::timeout(Duration::from_secs(2), events.recv())
                .await
                .unwrap()
                .unwrap();
            if event.sequence != 0 {
                assert!(event.sequence > cursor);
                replayed_sequences.push(event.sequence);
            }
            if event.kind == "sync_caught_up" {
                assert_eq!(event.data["replayed"], serde_json::json!(1));
                assert_eq!(event.data["reset"], serde_json::json!(false));
                assert_eq!(replayed_sequences.len(), 1);
                break;
            }
        }
    }

    #[tokio::test]
    #[cfg_attr(windows, ignore = "drives bash with stty")]
    async fn large_labelled_input_round_trips() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        tokio::spawn(run_server(root.clone(), 100));
        let deadline = Instant::now() + Duration::from_secs(5);
        let client = loop {
            if let Ok(client) = MuxClient::connect_root(&root, false).await {
                break Arc::new(client);
            }
            assert!(Instant::now() < deadline, "server did not start");
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let Response::CreatedSession(created) = client
            .request(Request::NewSession {
                label: Some("large-input".into()),
                window_label: None,
                spawn: SpawnRequest {
                    argv: vec![
                        "/bin/bash".into(),
                        "-c".into(),
                        "stty -echo 2>/dev/null; exec env PS1='bash-test$ ' /bin/bash --norc"
                            .into(),
                    ],
                    cwd: None,
                    keep_open: false,
                    resume: false,
                    shell: None,
                    shell_none: true,
                    interactive: false,
                    env: Vec::new(),
                    label: Some("shell".into()),
                    scrollback: None,
                    rows: None,
                    cols: None,
                    stream_output: false,
                },
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        let session = created.session_id.to_string();
        async fn capture_text(client: &MuxClient, session: &str) -> String {
            let Response::Capture(capture) = client
                .request(Request::Capture {
                    pane: Some("shell".into()),
                    session: Some(session.to_owned()),
                    window: None,
                    format: crate::model::CaptureFormat::Text,
                    trim: true,
                    unwrap: false,
                    since_revision: None,
                    lines: None,
                })
                .await
                .unwrap()
            else {
                panic!("unexpected response");
            };
            let text = capture.decode_bytes().unwrap();
            String::from_utf8_lossy(&text).into_owned()
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let text = capture_text(&client, &session).await;
            if text.contains("bash-test$") {
                break;
            }
            assert!(Instant::now() < deadline, "shell prompt missing: {text}");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let mut bytes = vec![b'#'; DIRECT_INPUT_MIN_BYTES];
        bytes.extend_from_slice(b"\necho large-direct-ok\n");
        input(&client, Some("shell".into()), Some(session.clone()), &bytes)
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let text = capture_text(&client, &session).await;
            if text.contains("large-direct-ok") {
                break;
            }
            assert!(Instant::now() < deadline, "capture missing output: {text}");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

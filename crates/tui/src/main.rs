use chrono::{DateTime, Utc};
use clap::{Args as ClapArgs, CommandFactory, Parser, Subcommand, ValueEnum};
use eyre::{Result, bail, eyre};
use hl_core::{
    AccountId, EngineCommand, EngineEvent, LoginMethod, McpState, NoticeLevel, ProviderId,
    SessionConfig, SessionId, SessionMeta, SessionSetting, UsageState, fold_search_text,
    folded_search_range,
};
use hl_engine::accounts;
use hl_engine::fake::{self, FakeOptions};
use hl_engine::history;
use hl_engine::live::{self, LiveOptions};
use hyperlattice::automation::{self, AutomationCommand};
use hyperlattice::clipboard::{self, ClipboardEntry};
use hyperlattice::context_cli::ContextCommand;
use hyperlattice::daemon::{self, DaemonCommand};
use hyperlattice::handoff_cli::HandoffCommand;
use hyperlattice::headless::{self, Permission as ExecPermission};
use hyperlattice::hosts;
use hyperlattice::mcp_server::McpServerOptions;
use hyperlattice::orchestrate::{OrchestrateCommand, OrchestrateContext};
use hyperlattice::paths::{Launch, Paths, launch_dir};
use hyperlattice::settings_transfer;
use hyperlattice::setup;
use hyperlattice::{export, runtime, watch};
use rayon::prelude::*;
use sha2::{Digest, Sha256};
use std::io::{IsTerminal, Read, Write, stdin, stdout};
use std::path::{Path, PathBuf};
use tokio::time::{Duration, Instant, timeout};

const API_KEY_ENV: &str = "HYPERLATTICE_API_KEY";

fn terminal_safe(text: &str) -> String {
    text.chars()
        .flat_map(|character| {
            if character.is_control() {
                character.escape_default().collect::<Vec<_>>()
            } else {
                vec![character]
            }
        })
        .collect()
}

fn project_id_matches(project: &hl_core::Project, wanted: &str) -> bool {
    project.id.to_string().eq_ignore_ascii_case(wanted)
        || history::legacy_project_id(&project.root)
            .to_string()
            .eq_ignore_ascii_case(wanted)
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum EngineKind {
    #[value(alias = "live-usage")]
    Live,
    Fake,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum CliLoginMethod {
    Browser,
    Acp,
    #[value(alias = "token")]
    ApiKey,
    #[value(alias = "terminal")]
    Cli,
    Folder,
}

impl From<CliLoginMethod> for LoginMethod {
    fn from(value: CliLoginMethod) -> Self {
        match value {
            CliLoginMethod::Browser => Self::Browser,
            CliLoginMethod::Acp => Self::Acp,
            CliLoginMethod::ApiKey => Self::Token,
            CliLoginMethod::Cli => Self::Terminal,
            CliLoginMethod::Folder => Self::Folder,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "hyperlattice",
    version,
    about = "Interactive terminal for coding agents"
)]
struct Args {
    #[arg(long, value_enum, default_value_t = EngineKind::Live)]
    engine: EngineKind,
    #[arg(long, global = true)]
    config_dir: Option<PathBuf>,
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[arg(
        long,
        global = true,
        help = "Use one absolute folder for config and data"
    )]
    home: Option<PathBuf>,
    #[arg(
        long,
        value_name = "tcp://host:port",
        help = "Connect to a remote Hyperlattice daemon"
    )]
    engine_server: Option<String>,
    #[arg(
        long,
        value_name = "TOKEN",
        help = "Remote Hyperlattice daemon token (or HYPERLATTICE_ENGINE_TOKEN)"
    )]
    engine_token: Option<String>,
    #[arg(
        long,
        global = true,
        value_name = "LABEL_OR_NAME",
        help = "Run a `mux` API command on a saved machine from `hyperlattice machine list`"
    )]
    machine: Option<String>,
    #[command(subcommand)]
    command: Option<CliCommand>,
}

struct NodeWatchRawMode;

fn enter_node_watch_raw_mode() -> Option<NodeWatchRawMode> {
    if !stdin().is_terminal() || !stdout().is_terminal() {
        return None;
    }
    crossterm::terminal::enable_raw_mode().ok()?;
    Some(NodeWatchRawMode)
}

impl Drop for NodeWatchRawMode {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

fn node_watch_exit_event(event: &crossterm::event::Event) -> bool {
    let crossterm::event::Event::Key(key) = event else {
        return false;
    };
    if matches!(key.kind, crossterm::event::KeyEventKind::Release) {
        return false;
    }
    match (key.code, key.modifiers) {
        (crossterm::event::KeyCode::Esc, modifiers) if modifiers.is_empty() => true,
        (crossterm::event::KeyCode::Char('q'), modifiers) if modifiers.is_empty() => true,
        (crossterm::event::KeyCode::Char('Q'), crossterm::event::KeyModifiers::SHIFT) => true,
        (crossterm::event::KeyCode::Char('c'), crossterm::event::KeyModifiers::CONTROL) => true,
        _ => false,
    }
}

async fn next_node_watch_event(
    events: Option<&mut crossterm::event::EventStream>,
) -> Option<std::io::Result<crossterm::event::Event>> {
    use futures_util::StreamExt as _;

    match events {
        Some(events) => events.next().await,
        None => std::future::pending().await,
    }
}

struct NodeWatchScreen;

fn enter_node_watch_screen() -> Result<NodeWatchScreen> {
    let mut stdout = stdout().lock();
    write!(stdout, "\x1b[?1049h")?;
    stdout.flush()?;
    Ok(NodeWatchScreen)
}

impl Drop for NodeWatchScreen {
    fn drop(&mut self) {
        let mut stdout = stdout().lock();
        let _ = write!(stdout, "\x1b[?1049l");
        let _ = stdout.flush();
    }
}

fn node_watch_terminal_size() -> (usize, usize) {
    crossterm::terminal::size()
        .map(|(width, height)| (usize::from(width).max(1), usize::from(height).max(1)))
        .unwrap_or((80, 24))
}

fn push_display_width_limited(output: &mut String, line: &str, width: usize) {
    let mut used = 0;
    for character in line.chars() {
        let character_width = unicode_width::UnicodeWidthChar::width(character).unwrap_or(0);
        if used + character_width > width {
            break;
        }
        output.push(character);
        used += character_width;
    }
}

fn node_watch_frame(text: &str, first_frame: bool, size: (usize, usize)) -> String {
    let (width, height) = size;
    let mut frame = String::with_capacity(text.len() + 32);
    if first_frame {
        frame.push_str("\x1b[2J");
    }
    frame.push_str("\x1b[H");
    for (index, line) in text.lines().take(height).enumerate() {
        if index > 0 {
            frame.push_str("\r\n");
        }
        frame.push_str("\x1b[2K");
        push_display_width_limited(&mut frame, line, width);
    }
    frame.push_str("\x1b[J");
    frame
}

#[derive(Debug, ClapArgs)]
struct NodeProbeArgs {
    #[arg(long, help = "Print machine-readable JSON")]
    json: bool,
    #[arg(long, default_value = "3s", help = "Per-node connect/status timeout")]
    timeout: String,
    #[arg(
        long,
        default_value_t = 16,
        help = "Maximum concurrent node probes (1-64)"
    )]
    jobs: usize,
    #[arg(long, help = "Do not start missing mux servers while probing")]
    no_autostart: bool,
    #[arg(long, help = "Read the last probe results without contacting nodes")]
    cached: bool,
    #[arg(long, help = "Fail when any node is offline")]
    strict: bool,
    #[arg(long, help = "Continuously refresh the live node table")]
    watch: bool,
    #[arg(long, default_value = "2s", help = "Watch refresh interval")]
    interval: String,
    #[arg(long, help = "Include unreachable speculative Tailscale candidates")]
    all: bool,
}

#[derive(Debug, Subcommand)]
enum CliCommand {
    #[command(about = "Run and manage the distributed Hyperlattice daemon")]
    Daemon {
        #[command(subcommand)]
        command: DaemonCommand,
    },
    #[command(about = "Manage persistent terminal multiplexor sessions")]
    Mux {
        #[command(flatten)]
        connection: hl_mux::cli::ConnectionArgs,
        #[command(subcommand)]
        command: hl_mux::cli::MuxCommand,
    },
    #[command(about = "Manage named remote mux hosts")]
    Hosts {
        #[command(subcommand)]
        command: hosts::HostsCommand,
    },
    #[command(about = "Manage saved remote machines")]
    Machine {
        #[command(subcommand)]
        command: hyperlattice::machine::MachineCommand,
    },
    #[command(about = "Create, transfer, inspect, and restore session handoff packages")]
    Handoff {
        #[command(subcommand)]
        command: HandoffCommand,
    },
    #[command(about = "Probe the local and named remote mux nodes")]
    Nodes {
        #[command(subcommand)]
        command: Option<hosts::NodesCommand>,
        #[command(flatten)]
        probe: NodeProbeArgs,
    },
    #[command(about = "Coordinate multiple agent workers")]
    Orchestrate {
        #[command(subcommand)]
        command: OrchestrateCommand,
    },
    #[command(about = "Print shell completions", visible_alias = "completions")]
    Completion {
        #[arg(value_enum)]
        shell: clap_complete::Shell,
        #[arg(long, help = "Install completions for bash, fish, or zsh")]
        install: bool,
    },
    #[command(about = "Read and write shared orchestration context")]
    Context {
        #[command(subcommand)]
        command: ContextCommand,
    },
    #[command(about = "Manage shared clipboard history", visible_alias = "clip")]
    Clipboard {
        #[command(subcommand)]
        command: ClipboardCommand,
    },
    #[command(about = "Export machine-independent settings without credentials")]
    ExportSettings {
        output: Option<PathBuf>,
        #[arg(long, help = "Replace an existing export file")]
        force: bool,
    },
    #[command(about = "Import settings exported on another machine")]
    ImportSettings {
        input: PathBuf,
        #[arg(long, help = "Replace existing settings")]
        force: bool,
    },
    #[command(about = "Add or connect an account (provider name or account slug)")]
    Login {
        target: String,
        #[arg(long)]
        label: Option<String>,
        #[arg(long, value_enum)]
        method: Option<CliLoginMethod>,
        #[arg(
            long,
            help = "API key (prefer the interactive prompt or HYPERLATTICE_API_KEY)"
        )]
        api_key: Option<String>,
        #[arg(long)]
        folder: Option<PathBuf>,
    },
    #[command(
        about = "Open an imported session directly in the interactive UI",
        visible_alias = "resume"
    )]
    Open {
        #[arg(help = "Session id, unique title, or @last for the most recently updated session")]
        session: String,
    },
    #[command(about = "List imported agent sessions")]
    Sessions {
        #[arg(long, help = "Print newline-delimited JSON")]
        json: bool,
        #[arg(long, help = "Include archived sessions")]
        archived: bool,
        #[arg(long, help = "Only list sessions for an account or provider")]
        account: Option<String>,
        #[arg(long, help = "Only list sessions for a project name, id, or folder")]
        project: Option<String>,
        #[arg(long, help = "Search transcript contents")]
        search: Option<String>,
        #[arg(long, help = "Include transcript snippets in search results")]
        snippets: bool,
        #[arg(
            long,
            default_value_t = 8,
            help = "Number of transcripts to search at once (1-32)"
        )]
        jobs: usize,
        #[arg(
            long,
            help = "Only list sessions updated since an RFC3339 time or relative age like 30m, 24h, or 7d"
        )]
        since: Option<String>,
        #[arg(long, help = "Maximum number of sessions to print")]
        limit: Option<usize>,
    },
    #[command(about = "Show or change a session's model, effort, mode, and permission")]
    Configure {
        #[arg(help = "Session id, or @last for the most recently updated session")]
        session: String,
        #[arg(long, help = "Model slug")]
        model: Option<String>,
        #[arg(long, help = "Model effort")]
        effort: Option<String>,
        #[arg(long, help = "Interaction mode")]
        mode: Option<String>,
        #[arg(long, help = "Permission mode")]
        permission: Option<String>,
        #[arg(long, conflicts_with = "no_fast", help = "Enable fast mode")]
        fast: bool,
        #[arg(long, help = "Disable fast mode")]
        no_fast: bool,
        #[arg(long, help = "Print machine-readable JSON")]
        json: bool,
    },
    #[command(about = "Summarize session activity across accounts and projects")]
    Stats {
        #[arg(long, help = "Print machine-readable JSON")]
        json: bool,
        #[arg(long, help = "Only include sessions for an account or provider")]
        account: Option<String>,
        #[arg(long, help = "Only include sessions for a project name, id, or folder")]
        project: Option<String>,
    },
    #[command(about = "Check this machine, install steps, and connect a first account")]
    Setup {
        #[arg(long, help = "Print diagnostics without prompting")]
        check: bool,
        #[arg(long, help = "Print machine-readable diagnostics without prompting")]
        json: bool,
        #[arg(long, help = "Install missing agent CLIs before connecting accounts")]
        install: bool,
        #[arg(
            long,
            help = "Fail unless an agent CLI and signed-in account are ready"
        )]
        strict: bool,
    },
    #[command(about = "Trust the exact worktree setup script configured in a repository")]
    TrustWorktreeSetup {
        #[arg(help = "Repository or project folder (defaults to the current directory)")]
        path: Option<PathBuf>,
    },
    #[command(about = "List imported projects and session counts")]
    Projects {
        #[arg(long, help = "Print newline-delimited JSON")]
        json: bool,
    },
    #[command(about = "List connected agent accounts")]
    Accounts {
        #[arg(long, help = "Print newline-delimited JSON")]
        json: bool,
        #[arg(long, help = "Only list an account or provider")]
        account: Option<String>,
    },
    #[command(about = "List agent models and efforts available to each account")]
    Models {
        #[arg(long, help = "Print newline-delimited JSON")]
        json: bool,
        #[arg(long, help = "Only list models for an account or provider")]
        account: Option<String>,
    },
    #[command(about = "Print account quota usage without the UI")]
    Usage {
        #[arg(long, help = "Print newline-delimited JSON")]
        json: bool,
        #[arg(long, help = "Only print usage for an account or provider")]
        account: Option<String>,
        #[arg(long, help = "Include tokens spent in the last 5 hours and 7 days")]
        spend: bool,
    },
    #[command(about = "Print MCP server status without the UI")]
    Mcp {
        #[arg(long, help = "Print newline-delimited JSON")]
        json: bool,
        #[arg(long, help = "Only print MCP status for an account or provider")]
        account: Option<String>,
    },
    #[command(about = "Serve Hyperlattice control tools over stdio MCP")]
    McpServer,
    #[command(about = "Export an imported session transcript")]
    Export {
        #[arg(help = "Session id, or @last for the most recently updated session")]
        session: String,
        output: PathBuf,
        #[arg(
            long,
            value_enum,
            help = "Override the format inferred from the output extension"
        )]
        format: Option<export::ExportFormat>,
    },
    #[command(about = "Export imported session transcripts to a folder")]
    ExportAll {
        output_dir: PathBuf,
        #[arg(help = "Only export these session ids")]
        sessions: Vec<String>,
        #[arg(long, value_enum, help = "Export format (defaults to Markdown)")]
        format: Option<export::ExportFormat>,
        #[arg(long, help = "Include archived sessions")]
        archived: bool,
        #[arg(long, help = "Only export sessions for an account or provider")]
        account: Option<String>,
        #[arg(long, help = "Only export sessions for a project name, id, or folder")]
        project: Option<String>,
        #[arg(long, help = "Print newline-delimited JSON")]
        json: bool,
        #[arg(
            long,
            default_value_t = 8,
            help = "Number of transcripts to load at once (1-32)"
        )]
        jobs: usize,
        #[arg(
            long,
            help = "Only export sessions updated since an RFC3339 time or relative age like 30m, 24h, or 7d"
        )]
        since: Option<String>,
        #[arg(long, help = "Maximum number of sessions to export")]
        limit: Option<usize>,
    },
    #[command(about = "Run a prompt whenever files change")]
    Watch {
        path: PathBuf,
        prompt: String,
        #[arg(
            long,
            default_value_t = 500,
            help = "Quiet time before running, in milliseconds"
        )]
        debounce_ms: u64,
        #[arg(long, help = "Exit after the first prompt run")]
        once: bool,
        #[arg(
            long,
            help = "Include .git, target, node_modules, and other generated directories"
        )]
        include_generated: bool,
        #[arg(
            long = "ignore",
            help = "Ignore changes matching this glob, relative to the watched path"
        )]
        ignore: Vec<String>,
        #[arg(long, help = "Continue an existing session for every triggered prompt")]
        session: Option<String>,
        #[arg(long)]
        account: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        effort: Option<String>,
        #[arg(
            long,
            conflicts_with = "model",
            help = "Use the provider default model"
        )]
        clear_model: bool,
        #[arg(
            long,
            conflicts_with = "effort",
            help = "Use the provider default effort"
        )]
        clear_effort: bool,
        #[arg(long, value_enum, default_value_t = ExecPermission::Auto)]
        permission: ExecPermission,
        #[arg(long)]
        timeout: Option<u64>,
        #[arg(long, help = "Print newline-delimited JSON events")]
        json: bool,
    },
    #[command(about = "Archive an imported session")]
    Archive {
        #[arg(help = "Session id, or @last for the most recently updated active session")]
        session: String,
    },
    #[command(about = "Restore an archived imported session")]
    Unarchive {
        #[arg(help = "Session id, or @last for the most recently updated archived session")]
        session: String,
    },
    #[command(about = "Run one prompt without the interactive UI")]
    Exec {
        prompt: String,
        #[arg(
            long,
            action = clap::ArgAction::Append,
            help = "Continue an existing session instead of creating one; repeat to fan out across sessions"
        )]
        session: Vec<String>,
        #[arg(
            long,
            default_value_t = 1,
            help = "Run repeated --session targets concurrently, up to N at a time"
        )]
        jobs: usize,
        #[arg(
            long,
            conflicts_with = "session",
            help = "Continue the most recent session"
        )]
        last: bool,
        #[arg(long, help = "Fork an existing session instead of creating one")]
        fork: Option<String>,
        #[arg(
            long,
            hide = true,
            help = "Require an existing session's working directory to exist locally"
        )]
        require_local_session_cwd: bool,
        #[arg(long, help = "Run the prompt in a new Git worktree")]
        worktree: bool,
        #[arg(long, help = "Branch name for --worktree")]
        branch: Option<String>,
        #[arg(long)]
        account: Option<String>,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        effort: Option<String>,
        #[arg(
            long,
            conflicts_with = "model",
            help = "Use the provider default model"
        )]
        clear_model: bool,
        #[arg(
            long,
            conflicts_with = "effort",
            help = "Use the provider default effort"
        )]
        clear_effort: bool,
        #[arg(long, value_enum, default_value_t = ExecPermission::Auto)]
        permission: ExecPermission,
        #[arg(long)]
        timeout: Option<u64>,
        #[arg(long)]
        output_last_message: Option<PathBuf>,
        #[arg(long, help = "Print newline-delimited JSON events")]
        json: bool,
        #[arg(long, value_name = "HOST", help = "Run on a federated daemon node")]
        node: Option<String>,
        #[command(flatten)]
        placement: daemon::PlacementOptions,
        #[arg(long, help = "Attach an image to the prompt")]
        image: Vec<PathBuf>,
        #[arg(long, help = "Attach a file to the prompt")]
        file: Vec<PathBuf>,
        #[arg(long, hide = true)]
        inherited_pool_slot_fd: Option<i32>,
    },
    #[command(about = "Manage recurring prompt automations")]
    Automation {
        #[command(subcommand)]
        command: AutomationCommand,
    },
    #[command(about = "Delete a session from Hyperlattice")]
    Delete {
        #[arg(help = "Session id, or @last for the most recently updated session")]
        session: String,
    },
}

#[derive(Debug, Subcommand)]
enum ClipboardCommand {
    #[command(about = "Copy text or standard input into shared clipboard history")]
    Copy {
        text: Option<String>,
        #[arg(long, help = "Record history without writing the system clipboard")]
        no_system: bool,
        #[arg(
            long,
            conflicts_with = "no_system",
            help = "Write the system clipboard without recording history"
        )]
        no_history: bool,
    },
    #[command(about = "Print an entry from shared clipboard history")]
    Paste {
        #[arg(
            long,
            conflicts_with = "search",
            help = "1-based entry number, newest first"
        )]
        index: Option<usize>,
        #[arg(long, help = "Paste the newest entry containing this text")]
        search: Option<String>,
        #[arg(long, help = "Also copy the entry to the system clipboard")]
        system: bool,
    },
    #[command(about = "List shared clipboard history, newest first")]
    List {
        #[arg(long, help = "Print newline-delimited JSON")]
        json: bool,
        #[arg(long, help = "Only list entries containing this text")]
        search: Option<String>,
        #[arg(long, help = "Maximum number of entries to print")]
        limit: Option<usize>,
    },
    #[command(about = "Remove one entry from shared clipboard history")]
    Remove {
        #[arg(
            long,
            conflicts_with = "search",
            help = "1-based entry number, newest first"
        )]
        index: Option<usize>,
        #[arg(long, help = "Remove the newest entry containing this text")]
        search: Option<String>,
    },
    #[command(about = "Export shared clipboard history as newline-delimited JSON")]
    Export {
        output: PathBuf,
        #[arg(long, help = "Replace an existing export file")]
        force: bool,
    },
    #[command(about = "Merge entries from a clipboard history export")]
    Import {
        input: PathBuf,
        #[arg(long, help = "Report what would import without changing history")]
        dry_run: bool,
        #[arg(long, help = "Replace existing entries when imported ids match")]
        replace: bool,
    },
    #[command(about = "Clear shared clipboard history")]
    Clear {
        #[arg(long, help = "Keep this many newest entries")]
        keep: Option<usize>,
        #[arg(long, help = "Only remove entries older than an age like 24h or 7d")]
        older_than: Option<String>,
    },
    #[command(about = "Send a clipboard history entry to another machine over SSH")]
    Send {
        destination: String,
        #[arg(long, help = "1-based entry number, newest first")]
        index: Option<usize>,
        #[arg(long, help = "Send the newest entry containing this text")]
        search: Option<String>,
        #[arg(long)]
        port: Option<u16>,
        #[arg(long)]
        identity: Option<PathBuf>,
    },
    #[command(about = "Receive the newest clipboard entry from another machine over SSH")]
    Receive {
        destination: String,
        #[arg(long)]
        port: Option<u16>,
        #[arg(long)]
        identity: Option<PathBuf>,
        #[arg(
            long,
            help = "Record history without writing the local system clipboard"
        )]
        no_system: bool,
    },
    #[command(about = "Record system clipboard text as it changes")]
    Watch {
        #[arg(long, default_value_t = 500, help = "Polling interval in milliseconds")]
        interval_ms: u64,
        #[arg(long, help = "Record the current text once and exit")]
        once: bool,
        #[arg(long, help = "Do not record clipboard text containing this text")]
        exclude: Vec<String>,
        #[arg(long, help = "Read newline-delimited exclusion text from a file")]
        exclude_file: Option<PathBuf>,
    },
}

fn main() -> Result<()> {
    clap_complete::CompleteEnv::with_factory(Args::command).complete();
    let args = Args::parse();
    if args.machine.is_some() && !matches!(&args.command, Some(CliCommand::Mux { .. })) {
        bail!("--machine only applies to `hyperlattice mux` commands that talk to a mux server");
    }
    if matches!(&args.command, Some(CliCommand::Handoff { .. })) {
        let paths = Paths::resolve(
            args.config_dir.clone(),
            args.data_dir.clone(),
            args.home.clone(),
        )?;
        let Some(CliCommand::Handoff { command }) = args.command else {
            unreachable!()
        };
        return hyperlattice::handoff_cli::run(&paths, command);
    }
    if let Some(CliCommand::ExportAll { jobs, .. }) = &args.command {
        let _ = rayon::ThreadPoolBuilder::new()
            .num_threads(*jobs)
            .build_global();
    }
    let batch = args.command.is_some();
    let runtime = if batch {
        tokio::runtime::Builder::new_current_thread()
    } else {
        tokio::runtime::Builder::new_multi_thread()
    }
    .enable_all()
    .build()?;
    match runtime.block_on(run_cli(args)) {
        Err(error) if is_broken_pipe(&error) => std::process::exit(0),
        result => result,
    }
}

fn engine_name(engine: EngineKind) -> &'static str {
    match engine {
        EngineKind::Live => "live",
        EngineKind::Fake => "fake",
    }
}

fn is_broken_pipe(error: &eyre::Report) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::BrokenPipe)
    })
}

async fn remote_client_options(
    paths: &Paths,
    endpoint: String,
    token_override: Option<String>,
    client: String,
) -> Result<hl_engine::remote::RemoteClientOptions> {
    let token = match token_override
        .or_else(|| std::env::var("HYPERLATTICE_ENGINE_TOKEN").ok())
        .or_else(|| daemon::token_for_endpoint(paths, &endpoint))
    {
        Some(token) => token,
        None if endpoint.starts_with("ssh://") => {
            hl_engine::remote::ensure_ssh_daemon(&endpoint).await?
        }
        None => {
            return Err(eyre!(
                "remote engine requires --engine-token or HYPERLATTICE_ENGINE_TOKEN"
            ));
        }
    };
    Ok(hl_engine::remote::RemoteClientOptions {
        endpoint,
        token,
        client,
    })
}

struct ConfigureSessionRequest {
    target: String,
    engine_server: Option<String>,
    engine_token: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    mode: Option<String>,
    permission: Option<String>,
    fast: bool,
    no_fast: bool,
    json: bool,
}

fn configure_text(value: Option<String>, flag: &str) -> Result<Option<String>> {
    match value {
        Some(value) if value.trim().is_empty() => bail!("{flag} cannot be empty"),
        Some(value) => Ok(Some(value)),
        None => Ok(None),
    }
}

async fn configure_session(
    paths: Paths,
    engine_kind: EngineKind,
    adopt_defaults: bool,
    request: ConfigureSessionRequest,
) -> Result<()> {
    let last = request.target == "@last";
    let wanted = (!last)
        .then(|| {
            request
                .target
                .parse::<SessionId>()
                .map_err(|_| eyre!("invalid session id {}", request.target))
        })
        .transpose()?;
    let workspace = std::env::current_dir().ok();
    let mut engine = if let Some(endpoint) = request.engine_server.clone() {
        if !matches!(engine_kind, EngineKind::Live) {
            bail!("--engine-server requires the live engine");
        }
        hl_engine::remote::connect_remote(
            remote_client_options(
                &paths,
                endpoint,
                request.engine_token.clone(),
                "hyperlattice-configure".into(),
            )
            .await?,
        )
    } else {
        match engine_kind {
            EngineKind::Live => live::spawn(LiveOptions {
                data: paths.data.clone(),
                adopt: adopt_defaults,
                workspace,
                scan_history: true,
                startup_usage: false,
                startup_spend: false,
            }),
            EngineKind::Fake => fake::spawn(FakeOptions {
                fixture_root: workspace,
                ..FakeOptions::default()
            }),
        }
    };
    let snapshot = loop {
        match timeout(Duration::from_secs(30), engine.events.recv()).await {
            Ok(Some(EngineEvent::Snapshot(snapshot))) => break snapshot,
            Ok(Some(_)) => {}
            Ok(None) => bail!("engine stopped before startup completed"),
            Err(_) => bail!("engine startup timed out"),
        }
    };
    let meta = if last {
        snapshot.sessions.iter().max_by_key(|meta| meta.updated_at)
    } else {
        snapshot
            .sessions
            .iter()
            .find(|meta| Some(meta.id) == wanted)
    };
    let Some(meta) = meta.cloned() else {
        let _ = engine.commands.send(EngineCommand::Shutdown);
        if last {
            bail!("no sessions are available to configure");
        }
        bail!("no session matches {}", request.target);
    };
    let session = meta.id;
    let mut config = SessionConfig::default();
    while let Ok(event) = engine.events.try_recv() {
        if let EngineEvent::SessionConfig {
            session: configured,
            config: current,
        } = event
            && configured == session
        {
            config = current;
        }
    }

    let mut settings = Vec::new();
    if let Some(value) = configure_text(request.model, "--model")? {
        settings.push(SessionSetting::Model(value));
    }
    if let Some(value) = configure_text(request.effort, "--effort")? {
        settings.push(SessionSetting::Effort(value));
    }
    if let Some(value) = configure_text(request.mode, "--mode")? {
        settings.push(SessionSetting::Mode(value));
    }
    if let Some(value) = configure_text(request.permission, "--permission")? {
        settings.push(SessionSetting::Permission(value));
    }
    if request.fast {
        settings.push(SessionSetting::Fast(true));
    }
    if request.no_fast {
        settings.push(SessionSetting::Fast(false));
    }
    let matches = |config: &SessionConfig| {
        settings.iter().all(|setting| match setting {
            SessionSetting::Model(value) => config.model.as_ref() == Some(value),
            SessionSetting::Effort(value) => config.effort.as_ref() == Some(value),
            SessionSetting::Mode(value) => config.mode.as_ref() == Some(value),
            SessionSetting::Permission(value) => config.permission.as_ref() == Some(value),
            SessionSetting::Fast(value) => config.fast == *value,
            SessionSetting::ClearModel => config.model.is_none(),
            SessionSetting::ClearEffort => config.effort.is_none(),
            SessionSetting::UsageResume(reset) => config.usage_resume_reset == *reset,
        })
    };
    for setting in settings.iter().cloned() {
        engine
            .commands
            .send(EngineCommand::SetSessionConfig { session, setting })?;
    }
    while !matches(&config) {
        match timeout(Duration::from_secs(30), engine.events.recv()).await {
            Ok(Some(EngineEvent::SessionConfig {
                session: configured,
                config: current,
            })) if configured == session => {
                config = current;
            }
            Ok(Some(_)) => {}
            Ok(None) => bail!("engine stopped while configuring the session"),
            Err(_) => bail!("configuring the session timed out"),
        }
    }
    let _ = engine.commands.send(EngineCommand::Shutdown);

    let account = snapshot
        .accounts
        .iter()
        .find(|account| account.id == meta.account);
    if request.json {
        let row = serde_json::json!({
            "session": session,
            "title": meta.title,
            "account": account.map(|account| account.slug()),
            "provider": account.map(|account| account.provider.slug()),
            "model": config.model,
            "effort": config.effort,
            "mode": config.mode,
            "permission": config.permission,
            "fast": config.fast,
        });
        println!("{}", serde_json::to_string(&row)?);
    } else {
        let account_slug = account.map(|account| account.slug());
        println!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            session,
            account_slug.as_deref().unwrap_or("-"),
            account.map_or("-", |account| account.provider.slug()),
            config.model.as_deref().unwrap_or("-"),
            config.effort.as_deref().unwrap_or("-"),
            config.mode.as_deref().unwrap_or("-"),
            config.permission.as_deref().unwrap_or("-"),
            config.fast,
        );
    }
    Ok(())
}

async fn delete_session(
    paths: Paths,
    engine_kind: EngineKind,
    adopt_defaults: bool,
    session: &str,
) -> Result<()> {
    let last = session == "@last";
    let wanted = (!last)
        .then(|| {
            session
                .parse::<SessionId>()
                .map_err(|_| eyre!("invalid session id {session}"))
        })
        .transpose()?;
    let workspace = std::env::current_dir().ok();
    let mut engine = match engine_kind {
        EngineKind::Live => live::spawn(LiveOptions {
            data: paths.data.clone(),
            adopt: adopt_defaults,
            workspace,
            scan_history: true,
            startup_usage: false,
            startup_spend: false,
        }),
        EngineKind::Fake => fake::spawn(FakeOptions {
            fixture_root: workspace,
            ..FakeOptions::default()
        }),
    };
    let snapshot = match timeout(Duration::from_secs(30), engine.events.recv()).await {
        Ok(Some(EngineEvent::Snapshot(snapshot))) => snapshot,
        Ok(Some(_)) => bail!("engine sent an unexpected startup event"),
        Ok(None) => bail!("engine stopped before startup completed"),
        Err(_) => bail!("engine startup timed out"),
    };
    let meta = if last {
        snapshot.sessions.iter().max_by_key(|meta| meta.updated_at)
    } else {
        snapshot
            .sessions
            .iter()
            .find(|meta| Some(meta.id) == wanted)
    };
    let Some(meta) = meta else {
        let _ = engine.commands.send(EngineCommand::Shutdown);
        if last {
            bail!("no sessions are available");
        }
        bail!("no session matches {}", wanted.unwrap());
    };
    let id = meta.id;
    let title = meta.title.clone();
    engine
        .commands
        .send(EngineCommand::DeleteSession { session: id })?;
    loop {
        match timeout(Duration::from_secs(30), engine.events.recv()).await {
            Ok(Some(EngineEvent::SessionRemoved(removed))) if removed == id => break,
            Ok(Some(_)) => {}
            Ok(None) => bail!("engine stopped while deleting the session"),
            Err(_) => bail!("deleting the session timed out"),
        }
    }
    println!("Deleted {id} {title}");
    let _ = engine.commands.send(EngineCommand::Shutdown);
    Ok(())
}
async fn run_set_archived(
    engine_kind: EngineKind,
    config_dir: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    home: Option<PathBuf>,
    adopt_defaults: bool,
    target: &str,
    archived: bool,
) -> Result<()> {
    let last = target == "@last";
    let wanted = (!last)
        .then(|| {
            target
                .parse::<SessionId>()
                .map_err(|_| eyre!("invalid session id {target}"))
        })
        .transpose()?;
    let paths = Paths::resolve(config_dir, data_dir, home)?;
    let workspace = std::env::current_dir().ok();
    let mut engine = match engine_kind {
        EngineKind::Live => live::spawn(LiveOptions {
            data: paths.data.clone(),
            adopt: adopt_defaults,
            workspace,
            scan_history: true,
            startup_usage: false,
            startup_spend: false,
        }),
        EngineKind::Fake => fake::spawn(FakeOptions {
            fixture_root: workspace,
            ..FakeOptions::default()
        }),
    };
    let snapshot = match timeout(Duration::from_secs(30), engine.events.recv()).await {
        Ok(Some(EngineEvent::Snapshot(snapshot))) => snapshot,
        Ok(Some(_)) => bail!("engine sent an unexpected startup event"),
        Ok(None) => bail!("engine stopped before startup completed"),
        Err(_) => bail!("engine startup timed out"),
    };
    let meta = if last {
        snapshot
            .sessions
            .iter()
            .filter(|meta| meta.archived != archived)
            .max_by_key(|meta| meta.updated_at)
    } else {
        snapshot
            .sessions
            .iter()
            .find(|meta| Some(meta.id) == wanted)
    };
    let Some(meta) = meta else {
        let _ = engine.commands.send(EngineCommand::Shutdown);
        if last {
            if archived {
                bail!("no active sessions are available to archive");
            }
            bail!("no archived sessions are available to restore");
        }
        bail!("no session matches {target}");
    };
    let session = meta.id;
    if meta.archived != archived {
        if archived {
            engine
                .commands
                .send(EngineCommand::ArchiveSession { session })?;
        } else {
            engine
                .commands
                .send(EngineCommand::UnarchiveSession { session })?;
        }
        loop {
            match timeout(Duration::from_secs(10), engine.events.recv()).await {
                Ok(Some(EngineEvent::SessionUpserted(updated)))
                    if updated.id == session && updated.archived == archived =>
                {
                    break;
                }
                Ok(Some(EngineEvent::Notice(notice)))
                    if notice.level == NoticeLevel::Warning
                        && notice.text.contains("archived chats") =>
                {
                    bail!("couldn't save the archived state: {}", notice.text);
                }
                Ok(Some(_)) => {}
                Ok(None) => bail!("engine stopped while updating the session"),
                Err(_) => bail!("updating the session timed out"),
            }
        }
    }
    let _ = engine.commands.send(EngineCommand::Shutdown);
    if meta.archived == archived {
        println!(
            "{} {session}",
            if archived {
                "Already archived"
            } else {
                "Already active"
            }
        );
    } else {
        println!(
            "{} {session}",
            if archived { "Archived" } else { "Unarchived" }
        );
    }
    Ok(())
}

fn absolute_cli_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    }
}

fn copied_path_flags(
    config_arg: bool,
    data_arg: bool,
    home_arg: bool,
    config_env: bool,
    data_env: bool,
    home_env: bool,
) -> (bool, bool) {
    (
        config_arg || home_arg || config_env || home_env,
        data_arg || home_arg || data_env || home_env,
    )
}

fn engine_token_unavailable(
    endpoint: &str,
    explicit: Option<&str>,
    environment: Option<&str>,
    stored: Option<&str>,
) -> bool {
    !endpoint.starts_with("ssh://")
        && explicit.is_some_and(|token| environment != Some(token) && stored != Some(token))
}

async fn run_cli(mut args: Args) -> Result<()> {
    let adopt_defaults = args.data_dir.is_none()
        && args.home.is_none()
        && std::env::var_os("HYPERLATTICE_DATA_DIR").is_none()
        && std::env::var_os("HYPERLATTICE_HOME").is_none();
    let default_paths = args.config_dir.is_none()
        && args.data_dir.is_none()
        && args.home.is_none()
        && std::env::var_os("HYPERLATTICE_CONFIG_DIR").is_none()
        && std::env::var_os("HYPERLATTICE_DATA_DIR").is_none()
        && std::env::var_os("HYPERLATTICE_HOME").is_none();
    let config_arg = args.config_dir.is_some();
    let data_arg = args.data_dir.is_some();
    let home_arg = args.home.is_some();
    let explicit_config_path = config_arg || home_arg;
    let explicit_data_path = data_arg || home_arg;
    let daemon_connect = match &args.command {
        Some(CliCommand::Daemon {
            command:
                DaemonCommand::Connect {
                    node,
                    placement,
                    session,
                },
        }) => Some((node.clone(), placement.clone(), session.clone())),
        _ => None,
    };
    if let Some((node, placement, session)) = daemon_connect {
        let paths = Paths::resolve(
            args.config_dir.clone(),
            args.data_dir.clone(),
            args.home.clone(),
        )?;
        args.engine_server = Some(
            daemon::connect_endpoint(&paths, adopt_defaults, node.as_deref(), &placement).await?,
        );
        args.command = session.map(|session| CliCommand::Open { session });
    }
    let live_engine = matches!(args.engine, EngineKind::Live) && args.engine_server.is_none();
    let requested_session = match &args.command {
        Some(CliCommand::Open { session }) => Some(session.clone()),
        _ => None,
    };
    match args.command {
        Some(CliCommand::McpServer) => {
            let engine = engine_name(args.engine);
            let engine_server = args.engine_server.clone();
            let engine_token = args.engine_token.clone();
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            return hyperlattice::mcp_server::run(McpServerOptions {
                paths,
                engine,
                engine_server,
                engine_token,
                explicit_config_path,
                explicit_data_path,
            })
            .await;
        }
        Some(CliCommand::Daemon { command }) => {
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            return daemon::run(&paths, adopt_defaults, command).await;
        }
        Some(CliCommand::Mux {
            command,
            mut connection,
        }) => {
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            if let Some(machine) = args.machine.as_deref() {
                return hyperlattice::machine::run_mux_on_machine(
                    &paths, machine, command, connection,
                )
                .await;
            }
            if let Some(host) = connection.host.take() {
                let remote = hosts::resolve(&paths, &host)?;
                connection = hosts::connection_args(&remote);
            }
            return hl_mux::cli::run_mux(paths.data.join("mux"), command, connection).await;
        }
        Some(CliCommand::Hosts { command }) => {
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            return hosts::run(&paths, command).await;
        }
        Some(CliCommand::Machine { command }) => {
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            return hyperlattice::machine::run(&paths, command).await;
        }
        Some(CliCommand::Handoff { command }) => {
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            return hyperlattice::handoff_cli::run(&paths, command);
        }
        Some(CliCommand::Nodes { command, probe }) => {
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            if let Some(command) = command {
                hosts::run_nodes_command(&paths, command).await?;
                return Ok(());
            }
            let timeout = hosts::parse_nodes_timeout(&probe.timeout)?;
            if probe.watch {
                if probe.json || probe.cached {
                    bail!("--watch requires live table output");
                }
                let interval = hosts::parse_nodes_timeout(&probe.interval)?;
                if interval < Duration::from_millis(100) {
                    bail!("--interval must be at least 100ms");
                }
                let mut interval = tokio::time::interval(interval);
                let mut ctrl_c = std::pin::pin!(tokio::signal::ctrl_c());
                let watch_raw_mode = enter_node_watch_raw_mode();
                let mut watch_events = watch_raw_mode
                    .as_ref()
                    .map(|_| crossterm::event::EventStream::new());
                let mut watch_screen = None;
                let mut first_frame = true;
                loop {
                    loop {
                        tokio::select! {
                            _ = &mut ctrl_c => return Ok(()),
                            event = next_node_watch_event(watch_events.as_mut()) => {
                                match event {
                                    Some(Ok(event)) if node_watch_exit_event(&event) => return Ok(()),
                                    Some(Ok(_)) => continue,
                                    Some(Err(_)) | None => {
                                        watch_events = None;
                                        continue;
                                    }
                                }
                            }
                            _ = interval.tick() => break,
                        }
                    }
                    let refresh = hosts::refresh_nodes_cache(
                        &paths,
                        timeout,
                        probe.jobs,
                        !probe.no_autostart,
                    );
                    let mut refresh = std::pin::pin!(refresh);
                    let reports = loop {
                        tokio::select! {
                            _ = &mut ctrl_c => return Ok(()),
                            event = next_node_watch_event(watch_events.as_mut()) => {
                                match event {
                                    Some(Ok(event)) if node_watch_exit_event(&event) => return Ok(()),
                                    Some(Ok(_)) => continue,
                                    Some(Err(_)) | None => {
                                        watch_events = None;
                                        continue;
                                    }
                                }
                            }
                            reports = &mut refresh => break reports?,
                        }
                    };
                    if watch_screen.is_none() {
                        watch_screen = Some(enter_node_watch_screen()?);
                    }
                    let mut text = hosts::node_reports_text(&reports, false, probe.all)?;
                    if watch_events.is_some() {
                        text.push_str("q/Esc quit\n");
                    }
                    let frame = node_watch_frame(&text, first_frame, node_watch_terminal_size());
                    first_frame = false;
                    let mut stdout = stdout().lock();
                    write!(stdout, "{frame}")?;
                    stdout.flush()?;
                    drop(stdout);
                    if probe.strict
                        && reports
                            .iter()
                            .any(|report| !report.online && (probe.all || !report.speculative))
                    {
                        bail!("one or more mux nodes are offline");
                    }
                }
            }
            let reports = hosts::nodes(
                &paths,
                probe.json,
                timeout,
                probe.jobs,
                !probe.no_autostart,
                probe.cached,
                probe.all,
            )
            .await?;
            if probe.strict
                && reports
                    .iter()
                    .any(|report| !report.online && (probe.all || !report.speculative))
            {
                bail!("one or more mux nodes are offline");
            }
            return Ok(());
        }
        Some(CliCommand::Orchestrate { command }) => {
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            return hyperlattice::orchestrate::run(
                OrchestrateContext {
                    config: paths.config,
                    data: paths.data,
                    engine: engine_name(args.engine),
                    explicit_config: explicit_config_path,
                    explicit_data: explicit_data_path,
                    adopt: adopt_defaults,
                },
                command,
            )
            .await;
        }
        Some(CliCommand::Automation { command }) => {
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            return automation::run(
                paths,
                command,
                engine_name(args.engine),
                explicit_config_path,
                explicit_data_path,
            )
            .await;
        }
        Some(CliCommand::Completion { shell, install }) => {
            let Some(completer) = dynamic_completer(shell) else {
                bail!("unsupported completion shell");
            };
            if install {
                install_completion(shell, completer)?;
            } else {
                completer.write_registration(
                    "COMPLETE",
                    "hyperlattice",
                    "hyperlattice",
                    "hyperlattice",
                    &mut stdout(),
                )?;
            }
            return Ok(());
        }
        Some(CliCommand::Context { command }) => {
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            return hyperlattice::context_cli::run(paths.data, command);
        }
        Some(CliCommand::Clipboard { command }) => {
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            return run_clipboard(paths.data, command);
        }
        Some(CliCommand::ExportSettings { output, force }) => {
            let output = output.unwrap_or_else(|| PathBuf::from("hyperlattice-settings.json"));
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            let count = settings_transfer::export(&paths, &output, force)?;
            println!("Exported {count} settings files to {}", output.display());
            return Ok(());
        }
        Some(CliCommand::ImportSettings { input, force }) => {
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            let count = settings_transfer::import(&paths, &input, force)?;
            println!("Imported {count} settings files. Restart Hyperlattice to use them.");
            return Ok(());
        }
        Some(CliCommand::Login {
            target,
            label,
            method,
            api_key,
            folder,
        }) => {
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            return run_cli_login(
                paths.data,
                adopt_defaults,
                target,
                label,
                method,
                api_key,
                folder,
            )
            .await;
        }
        Some(CliCommand::Configure {
            session,
            model,
            effort,
            mode,
            permission,
            fast,
            no_fast,
            json,
        }) => {
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            return configure_session(
                paths,
                args.engine,
                adopt_defaults,
                ConfigureSessionRequest {
                    target: session,
                    engine_server: args.engine_server.clone(),
                    engine_token: args.engine_token.clone(),
                    model,
                    effort,
                    mode,
                    permission,
                    fast,
                    no_fast,
                    json,
                },
            )
            .await;
        }
        Some(CliCommand::Sessions {
            json,
            archived,
            account,
            project,
            search,
            snippets,
            jobs,
            since,
            limit,
        }) => {
            for (flag, value) in [("--account", &account), ("--project", &project)] {
                if value
                    .as_deref()
                    .is_some_and(|value| value.trim().is_empty())
                {
                    bail!("{flag} cannot be empty");
                }
            }
            let since = since
                .as_deref()
                .map(parse_since)
                .transpose()
                .map_err(|error| eyre!("invalid --since: {error}"))?;
            if limit == Some(0) {
                bail!("--limit must be at least 1");
            }
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            let workspace = std::env::current_dir().ok();
            let mut engine = match args.engine {
                EngineKind::Live => live::spawn(LiveOptions {
                    data: paths.data.clone(),
                    adopt: adopt_defaults,
                    workspace,
                    scan_history: true,
                    startup_usage: false,
                    startup_spend: false,
                }),
                EngineKind::Fake => fake::spawn(FakeOptions {
                    fixture_root: workspace,
                    ..FakeOptions::default()
                }),
            };
            let snapshot = match timeout(Duration::from_secs(30), engine.events.recv()).await {
                Ok(Some(EngineEvent::Snapshot(snapshot))) => snapshot,
                Ok(Some(_)) => bail!("engine sent an unexpected startup event"),
                Ok(None) => bail!("engine stopped before startup completed"),
                Err(_) => bail!("engine startup timed out"),
            };
            let stdout = std::io::stdout();
            let mut out = std::io::BufWriter::new(stdout.lock());
            use std::io::Write;
            let wanted = account
                .as_deref()
                .map(str::trim)
                .filter(|requested| !requested.is_empty())
                .map(str::to_lowercase);
            if let Some(wanted) = &wanted {
                let matches = |account: &hl_core::Account| {
                    account.slug() == *wanted
                        || account.display_name().eq_ignore_ascii_case(wanted)
                        || account.provider.slug() == *wanted
                };
                if !snapshot.accounts.iter().any(matches) {
                    bail!("no account matches {}", account.as_deref().unwrap());
                }
            }
            let wanted_project = project
                .as_deref()
                .map(str::trim)
                .filter(|requested| !requested.is_empty())
                .map(str::to_owned);
            let wanted_project_path = wanted_project
                .as_deref()
                .and_then(|requested| std::fs::canonicalize(requested).ok());
            let project_matches = |project: &hl_core::Project, wanted: &str| {
                project_id_matches(project, wanted)
                    || project.name.eq_ignore_ascii_case(wanted)
                    || wanted_project_path.as_ref().is_some_and(|path| {
                        hl_core::paths::equivalent(
                            &std::fs::canonicalize(&project.root)
                                .unwrap_or_else(|_| project.root.clone()),
                            path,
                        )
                    })
            };
            if let Some(wanted) = &wanted_project
                && !snapshot
                    .projects
                    .iter()
                    .any(|project| project_matches(project, wanted))
            {
                bail!("no project matches {}", project.as_deref().unwrap());
            }
            let mut sessions: Vec<_> = snapshot
                .sessions
                .iter()
                .filter(|session| archived || !session.archived)
                .filter(|session| {
                    wanted.as_ref().is_none_or(|wanted| {
                        snapshot
                            .accounts
                            .iter()
                            .find(|account| account.id == session.account)
                            .is_some_and(|account| {
                                account.slug() == *wanted
                                    || account.display_name().eq_ignore_ascii_case(wanted)
                                    || account.provider.slug() == *wanted
                            })
                    })
                })
                .filter(|session| {
                    wanted_project.as_ref().is_none_or(|wanted| {
                        snapshot
                            .projects
                            .iter()
                            .find(|project| project.id == session.project)
                            .is_some_and(|project| project_matches(project, wanted))
                    })
                })
                .collect();
            sessions.sort_by_key(|session| (std::cmp::Reverse(session.updated_at), session.id));
            if let Some(since) = since {
                sessions.retain(|session| session.updated_at >= since);
            }
            let search_arg_empty = search
                .as_deref()
                .is_some_and(|query| query.trim().is_empty());
            let search = search
                .as_deref()
                .map(str::trim)
                .filter(|query| !query.is_empty())
                .map(fold_search_text);
            if search.is_none() && search_arg_empty {
                bail!("--search cannot be empty");
            }
            if snippets && search.is_none() {
                bail!("--snippets requires --search");
            }
            let mut match_counts = std::collections::HashMap::new();
            let mut search_hits = std::collections::HashMap::new();
            if let Some(query) = search.as_ref() {
                if !(1..=32).contains(&jobs) {
                    bail!("--jobs must be between 1 and 32");
                }
                let cache_key = session_search_cache_key(query, &sessions, args.engine);
                if let Some(cached) = read_session_search_cache(&paths.data, &cache_key) {
                    match_counts = cached;
                } else {
                    engine.commands.send(EngineCommand::CountHistoryBatch {
                        sessions: sessions.iter().map(|session| session.id).collect(),
                        query: query.clone(),
                        jobs,
                    })?;
                    loop {
                        match timeout(Duration::from_secs(30), engine.events.recv()).await {
                            Ok(Some(EngineEvent::HistoryMatchCounts { counts, errors })) => {
                                if let Some((session, error)) = errors.first() {
                                    let _ = engine.commands.send(EngineCommand::Shutdown);
                                    bail!("failed to load history for {session}: {error}");
                                }
                                match_counts = counts
                                    .into_iter()
                                    .filter(|(_, matches)| *matches > 0)
                                    .collect();
                                break;
                            }
                            Ok(Some(_)) => {}
                            Ok(None) => bail!("engine stopped while searching sessions"),
                            Err(_) => bail!("searching sessions timed out"),
                        }
                    }
                    write_session_search_cache(&paths.data, &cache_key, &match_counts);
                }
                sessions.retain(|session| match_counts.contains_key(&session.id));
            }
            if let Some(limit) = limit {
                sessions.truncate(limit);
            }
            if snippets
                && !sessions.is_empty()
                && let Some(query) = search.as_deref()
            {
                let mut pending: std::collections::HashMap<_, _> = sessions
                    .iter()
                    .map(|session| (session.id, &session.title))
                    .collect();
                engine.commands.send(EngineCommand::LoadHistoryBatch {
                    sessions: pending.keys().copied().collect(),
                    tool_content: true,
                })?;
                while !pending.is_empty() {
                    match timeout(Duration::from_secs(30), engine.events.recv()).await {
                        Ok(Some(EngineEvent::History {
                            session, events, ..
                        })) => {
                            let Some(title) = pending.remove(&session) else {
                                continue;
                            };
                            let title_match = fold_search_text(title).contains(query);
                            let snippet = transcript_snippet(&events, query);
                            search_hits.insert(session, (title_match, snippet));
                        }
                        Ok(Some(EngineEvent::HistoryError { session, error }))
                            if pending.contains_key(&session) =>
                        {
                            bail!("failed to load history for {session}: {error}");
                        }
                        Ok(Some(_)) => {}
                        Ok(None) => bail!("engine stopped while loading search snippets"),
                        Err(_) => bail!("loading search snippets timed out"),
                    }
                }
            }
            let _ = engine.commands.send(EngineCommand::Shutdown);
            let accounts: std::collections::HashMap<_, _> = snapshot
                .accounts
                .iter()
                .map(|account| (account.id, account))
                .collect();
            let projects: std::collections::HashMap<_, _> = snapshot
                .projects
                .iter()
                .map(|project| (project.id, project))
                .collect();
            for session in sessions {
                let account = accounts.get(&session.account).copied();
                if json {
                    let project = projects.get(&session.project).copied();
                    let row = serde_json::json!({
                        "session": session.id,
                        "title": session.title,
                        "account": account.map(|account| account.slug()),
                        "provider": account.map(|account| account.provider.slug()),
                        "project": session.project,
                        "project_name": project.map(|project| project.name.clone()),
                        "project_root": project.map(|project| project.root.clone()),
                        "cwd": session.cwd,
                        "branch": session.branch,
                        "updated_at": session.updated_at,
                        "archived": session.archived,
                        "worktree": session.worktree,
                        "parent": session.parent,
                        "matches": match_counts.get(&session.id),
                        "title_match": search_hits
                            .get(&session.id)
                            .is_some_and(|hit| hit.0),
                        "snippet": search_hits
                            .get(&session.id)
                            .and_then(|hit| hit.1.clone()),
                    });
                    serde_json::to_writer(&mut out, &row)?;
                    out.write_all(b"\n")?;
                } else {
                    if snippets {
                        writeln!(
                            out,
                            "{}\t{}\t{}\t{}",
                            session.id,
                            account.map_or_else(|| "unknown".into(), |account| account.slug()),
                            session.title,
                            search_hits
                                .get(&session.id)
                                .and_then(|hit| hit.1.as_deref())
                                .unwrap_or("")
                        )?;
                    } else {
                        writeln!(
                            out,
                            "{}\t{}\t{}",
                            session.id,
                            account.map_or_else(|| "unknown".into(), |account| account.slug()),
                            session.title
                        )?;
                    }
                }
            }
            out.flush()?;
            return Ok(());
        }
        Some(CliCommand::Stats {
            json,
            account,
            project,
        }) => {
            for (flag, value) in [("--account", &account), ("--project", &project)] {
                if value
                    .as_deref()
                    .is_some_and(|value| value.trim().is_empty())
                {
                    bail!("{flag} cannot be empty");
                }
            }
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            let workspace = std::env::current_dir().ok();
            let mut engine = match args.engine {
                EngineKind::Live => live::spawn(LiveOptions {
                    data: paths.data.clone(),
                    adopt: adopt_defaults,
                    workspace,
                    scan_history: true,
                    startup_usage: false,
                    startup_spend: false,
                }),
                EngineKind::Fake => fake::spawn(FakeOptions {
                    fixture_root: workspace,
                    ..FakeOptions::default()
                }),
            };
            let snapshot = match timeout(Duration::from_secs(30), engine.events.recv()).await {
                Ok(Some(EngineEvent::Snapshot(snapshot))) => snapshot,
                Ok(Some(_)) => bail!("engine sent an unexpected startup event"),
                Ok(None) => bail!("engine stopped before startup completed"),
                Err(_) => bail!("engine startup timed out"),
            };
            let wanted = account
                .as_deref()
                .map(str::trim)
                .filter(|requested| !requested.is_empty())
                .map(str::to_lowercase);
            let account_matches = |account: &hl_core::Account| {
                wanted.as_ref().is_none_or(|wanted| {
                    account.slug() == *wanted
                        || account.display_name().eq_ignore_ascii_case(wanted)
                        || account.provider.slug() == *wanted
                })
            };
            if wanted.is_some() && !snapshot.accounts.iter().any(&account_matches) {
                bail!("no account matches {}", account.as_deref().unwrap());
            }
            let wanted_project = project
                .as_deref()
                .map(str::trim)
                .filter(|requested| !requested.is_empty())
                .map(str::to_owned);
            let wanted_project_path = wanted_project
                .as_deref()
                .and_then(|requested| std::fs::canonicalize(requested).ok());
            let project_matches = |project: &hl_core::Project, wanted: &str| {
                project_id_matches(project, wanted)
                    || project.name.eq_ignore_ascii_case(wanted)
                    || wanted_project_path.as_ref().is_some_and(|path| {
                        hl_core::paths::equivalent(
                            &std::fs::canonicalize(&project.root)
                                .unwrap_or_else(|_| project.root.clone()),
                            path,
                        )
                    })
            };
            if let Some(wanted) = &wanted_project
                && !snapshot
                    .projects
                    .iter()
                    .any(|project| project_matches(project, wanted))
            {
                bail!("no project matches {}", project.as_deref().unwrap());
            }
            let sessions: Vec<_> = snapshot
                .sessions
                .iter()
                .filter(|session| {
                    snapshot
                        .accounts
                        .iter()
                        .find(|account| account.id == session.account)
                        .is_some_and(account_matches)
                })
                .filter(|session| {
                    wanted_project.as_ref().is_none_or(|wanted| {
                        snapshot
                            .projects
                            .iter()
                            .find(|project| project.id == session.project)
                            .is_some_and(|project| project_matches(project, wanted))
                    })
                })
                .collect();
            let _ = engine.commands.send(EngineCommand::Shutdown);
            let now = Utc::now();
            let mut providers: std::collections::BTreeMap<String, usize> =
                std::collections::BTreeMap::new();
            let mut projects: std::collections::BTreeMap<String, (String, usize)> =
                std::collections::BTreeMap::new();
            let mut project_ids = std::collections::BTreeSet::new();
            let mut account_ids = std::collections::BTreeSet::new();
            for session in &sessions {
                project_ids.insert(session.project);
                account_ids.insert(session.account);
                let provider = snapshot
                    .accounts
                    .iter()
                    .find(|account| account.id == session.account)
                    .map(|account| account.provider.slug().to_owned())
                    .unwrap_or_else(|| "unknown".into());
                *providers.entry(provider).or_default() += 1;
                let project = snapshot
                    .projects
                    .iter()
                    .find(|project| project.id == session.project)
                    .map(|project| project.name.clone())
                    .unwrap_or_else(|| session.project.to_string());
                projects
                    .entry(session.project.to_string())
                    .or_insert_with(|| (project, 0))
                    .1 += 1;
            }
            let latest = sessions.iter().map(|session| session.updated_at).max();
            let last_24h = sessions
                .iter()
                .filter(|session| now - session.updated_at <= chrono::Duration::hours(24))
                .count();
            let last_7d = sessions
                .iter()
                .filter(|session| now - session.updated_at <= chrono::Duration::days(7))
                .count();
            let stdout = std::io::stdout();
            let mut out = std::io::BufWriter::new(stdout.lock());
            use std::io::Write;
            if json {
                serde_json::to_writer(
                    &mut out,
                    &serde_json::json!({
                        "total": sessions.len(),
                        "unarchived": sessions.iter().filter(|session| !session.archived).count(),
                        "archived": sessions.iter().filter(|session| session.archived).count(),
                        "accounts": account_ids.len(),
                        "projects": project_ids.len(),
                        "last_24h": last_24h,
                        "last_7d": last_7d,
                        "latest_updated_at": latest,
                        "by_provider": providers,
                        "by_project": projects
                            .iter()
                            .map(|(id, (name, count))| {
                                serde_json::json!({"project": id, "name": name, "sessions": count})
                            })
                            .collect::<Vec<_>>(),
                    }),
                )?;
                out.write_all(b"\n")?;
            } else {
                writeln!(
                    out,
                    "sessions\ttotal={}\tunarchived={}\tarchived={}\tworktrees={}\tforks={}",
                    sessions.len(),
                    sessions.iter().filter(|session| !session.archived).count(),
                    sessions.iter().filter(|session| session.archived).count(),
                    sessions.iter().filter(|session| session.worktree).count(),
                    sessions
                        .iter()
                        .filter(|session| session.parent.is_some())
                        .count()
                )?;
                writeln!(
                    out,
                    "activity\tlast_24h={last_24h}\tlast_7d={last_7d}\tlatest={}",
                    latest
                        .map(|time| time.to_rfc3339())
                        .unwrap_or_else(|| "-".into())
                )?;
                writeln!(out, "accounts\t{}", account_ids.len())?;
                writeln!(out, "projects\t{}", project_ids.len())?;
                for (provider, count) in providers {
                    writeln!(out, "provider\t{provider}\t{count}")?;
                }
                for (_, (project, count)) in projects {
                    writeln!(out, "project\t{}\t{count}", terminal_safe(&project))?;
                }
            }
            out.flush()?;
            return Ok(());
        }
        Some(CliCommand::Setup {
            check,
            json,
            install,
            strict,
        }) => {
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            return Ok(setup::run(
                paths,
                adopt_defaults,
                setup::RunOptions {
                    check_only: check,
                    json,
                    install,
                    strict,
                    pause_before_launch: false,
                },
            )?);
        }
        Some(CliCommand::TrustWorktreeSetup { path }) => {
            let path = match path {
                Some(path) => path,
                None => std::env::current_dir()?,
            };
            match live::trust_worktree_setup(&path) {
                Ok(Some(key)) => {
                    println!(
                        "Trusted the current worktree setup script for {} ({})",
                        path.display(),
                        &key[..12]
                    );
                    return Ok(());
                }
                Ok(None) => bail!("no run_on_worktree_create script is configured there"),
                Err(error) => bail!("could not trust worktree setup script: {error}"),
            }
        }
        Some(CliCommand::Projects { json }) => {
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            let workspace = std::env::current_dir().ok();
            let mut engine = match args.engine {
                EngineKind::Live => live::spawn(LiveOptions {
                    data: paths.data.clone(),
                    adopt: adopt_defaults,
                    workspace,
                    scan_history: true,
                    startup_usage: false,
                    startup_spend: false,
                }),
                EngineKind::Fake => fake::spawn(FakeOptions {
                    fixture_root: workspace,
                    ..FakeOptions::default()
                }),
            };
            let snapshot = match timeout(Duration::from_secs(30), engine.events.recv()).await {
                Ok(Some(EngineEvent::Snapshot(snapshot))) => snapshot,
                Ok(Some(_)) => bail!("engine sent an unexpected startup event"),
                Ok(None) => bail!("engine stopped before startup completed"),
                Err(_) => bail!("engine startup timed out"),
            };
            let _ = engine.commands.send(EngineCommand::Shutdown);
            let mut projects = snapshot.projects;
            projects.sort_by_key(|project| (project.name.to_lowercase(), project.id));
            let stdout = std::io::stdout();
            let mut out = std::io::BufWriter::new(stdout.lock());
            use std::io::Write;
            let mut counts: std::collections::HashMap<hl_core::ProjectId, (usize, usize)> =
                std::collections::HashMap::new();
            for session in &snapshot.sessions {
                let count = counts.entry(session.project).or_default();
                count.0 += 1;
                count.1 += usize::from(session.archived);
            }
            for project in projects {
                let (sessions, archived) = counts.get(&project.id).copied().unwrap_or_default();
                if json {
                    let row = serde_json::json!({
                        "project": project.id,
                        "name": project.name,
                        "root": project.root,
                        "sessions": sessions,
                        "active_sessions": sessions - archived,
                        "archived_sessions": archived,
                    });
                    serde_json::to_writer(&mut out, &row)?;
                    out.write_all(
                        b"
",
                    )?;
                } else {
                    writeln!(
                        out,
                        "{}	{}	{}	{}",
                        project.id,
                        project.name,
                        project.root.display(),
                        sessions
                    )?;
                }
            }
            out.flush()?;
            return Ok(());
        }
        Some(CliCommand::Accounts { json, account }) => {
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            let profiles = accounts::Profiles::load(paths.data.clone(), adopt_defaults);
            let wanted = account
                .as_deref()
                .map(str::trim)
                .filter(|requested| !requested.is_empty())
                .map(str::to_ascii_lowercase);
            let matches = |account: &hl_core::Account, wanted: &str| {
                account.slug() == wanted
                    || account.display_name().eq_ignore_ascii_case(wanted)
                    || account.provider.slug() == wanted
            };
            let mut rows: Vec<(usize, hl_core::Account)> = Vec::new();
            if matches!(args.engine, EngineKind::Fake) {
                let workspace = std::env::current_dir().ok();
                let mut engine = fake::spawn(FakeOptions {
                    fixture_root: workspace,
                    ..FakeOptions::default()
                });
                let snapshot = match timeout(Duration::from_secs(30), engine.events.recv()).await {
                    Ok(Some(EngineEvent::Snapshot(snapshot))) => snapshot,
                    Ok(Some(_)) => bail!("engine sent an unexpected startup event"),
                    Ok(None) => bail!("engine stopped before startup completed"),
                    Err(_) => bail!("engine startup timed out"),
                };
                let _ = engine.commands.send(EngineCommand::Shutdown);
                rows = snapshot
                    .accounts
                    .into_iter()
                    .filter(|account| account.identity.is_some())
                    .filter(|account| {
                        wanted
                            .as_ref()
                            .is_none_or(|wanted| matches(account, wanted))
                    })
                    .enumerate()
                    .collect();
            } else {
                let candidates: Vec<_> = profiles
                    .accounts()
                    .iter()
                    .filter_map(|record| profiles.account(record.id, None))
                    .filter(|account| {
                        wanted
                            .as_ref()
                            .is_none_or(|wanted| matches(account, wanted))
                    })
                    .collect();
                let mut inspections = tokio::task::JoinSet::new();
                for (index, account) in candidates.into_iter().enumerate() {
                    let profiles = profiles.clone();
                    inspections.spawn(async move {
                        let inspection = accounts::inspect(&profiles, account.id).await;
                        (index, account, inspection)
                    });
                }
                while let Some(result) = inspections.join_next().await {
                    let (index, mut account, inspection) = result?;
                    match inspection {
                        accounts::AccountInspection::SignedIn { identity } => {
                            account.identity = identity;
                            rows.push((index, account));
                        }
                        accounts::AccountInspection::SignedOut => {}
                        accounts::AccountInspection::Unavailable(
                            "Codex CLI not found"
                            | "Claude CLI not found"
                            | "Devin CLI not found"
                            | "Cursor CLI not found",
                        ) => {}
                        accounts::AccountInspection::Unavailable(_) => rows.push((index, account)),
                    }
                }
            }
            if let Some(wanted) = &wanted
                && rows.is_empty()
            {
                bail!("no connected account matches {}", wanted);
            }
            rows.sort_by_key(|(index, _)| *index);
            let stdout = std::io::stdout();
            let mut out = std::io::BufWriter::new(stdout.lock());
            use std::io::Write;
            for (_, account) in rows {
                let login: Vec<_> = if account.login.is_empty() {
                    account.provider.login_methods()
                } else {
                    &account.login
                }
                .iter()
                .map(|method| method.id())
                .collect();
                let (profile, profile_path) = match &account.profile {
                    hl_core::Profile::Adopted => ("adopted", None),
                    hl_core::Profile::Isolated(path) => ("isolated", Some(path)),
                    hl_core::Profile::ApiKey { .. } => ("api-key", None),
                };
                if json {
                    let row = serde_json::json!({
                        "id": account.id,
                        "account": account.slug(),
                        "provider": account.provider.slug(),
                        "label": account.label,
                        "display_name": account.display_name(),
                        "email": account.identity.as_ref().map(|identity| identity.email.clone()),
                        "plan": account.identity.as_ref().and_then(|identity| identity.plan.clone()),
                        "profile": profile,
                        "profile_path": profile_path,
                        "login": login,
                        "removable": account.removable,
                    });
                    serde_json::to_writer(&mut out, &row)?;
                    out.write_all(b"\n")?;
                } else {
                    writeln!(
                        out,
                        "{}\t{}\t{}\t{}\t{}",
                        account.slug(),
                        account.provider.slug(),
                        account.label,
                        account
                            .identity
                            .as_ref()
                            .map_or("-", |identity| identity.email.as_str()),
                        profile
                    )?;
                }
            }
            out.flush()?;
            return Ok(());
        }
        Some(CliCommand::Models { json, account }) => {
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            let workspace = std::env::current_dir().ok();
            let mut engine = match args.engine {
                EngineKind::Live => live::spawn(LiveOptions {
                    data: paths.data.clone(),
                    adopt: adopt_defaults,
                    workspace,
                    scan_history: false,
                    startup_usage: false,
                    startup_spend: false,
                }),
                EngineKind::Fake => fake::spawn(FakeOptions {
                    fixture_root: workspace,
                    ..FakeOptions::default()
                }),
            };
            let snapshot = match timeout(Duration::from_secs(30), engine.events.recv()).await {
                Ok(Some(EngineEvent::Snapshot(snapshot))) => snapshot,
                Ok(Some(_)) => bail!("engine sent an unexpected startup event"),
                Ok(None) => bail!("engine stopped before startup completed"),
                Err(_) => bail!("engine startup timed out"),
            };
            let _ = engine.commands.send(EngineCommand::Shutdown);
            let wanted = account
                .as_deref()
                .map(str::trim)
                .filter(|requested| !requested.is_empty())
                .map(str::to_ascii_lowercase);
            let matches = |account: &hl_core::Account, wanted: &str| {
                account.slug() == wanted
                    || account.display_name().eq_ignore_ascii_case(wanted)
                    || account.provider.slug() == wanted
            };
            if let Some(wanted) = &wanted
                && !snapshot
                    .accounts
                    .iter()
                    .any(|account| matches(account, wanted))
            {
                bail!("no account matches {}", account.as_deref().unwrap());
            }
            let stdout = std::io::stdout();
            let mut out = std::io::BufWriter::new(stdout.lock());
            use std::io::Write;
            for account in snapshot.accounts.iter().filter(|account| {
                wanted
                    .as_ref()
                    .is_none_or(|wanted| matches(account, wanted))
            }) {
                let capabilities = snapshot
                    .capabilities
                    .iter()
                    .find(|(id, _)| *id == account.id)
                    .map(|(_, capabilities)| capabilities);
                if json {
                    let row = serde_json::json!({
                        "account": account.slug(),
                        "provider": account.provider.slug(),
                        "models": capabilities.map_or_else(Vec::new, |capabilities| capabilities.models.clone()),
                        "efforts": capabilities.map_or_else(Vec::new, |capabilities| capabilities.efforts.clone()),
                    });
                    serde_json::to_writer(&mut out, &row)?;
                    out.write_all(b"\n")?;
                } else {
                    let models =
                        capabilities.map_or(&[][..], |capabilities| capabilities.models.as_slice());
                    if models.is_empty() {
                        writeln!(
                            out,
                            "{}\t{}\t-\t-\t-",
                            account.slug(),
                            account.provider.slug(),
                        )?;
                    }
                    for model in models {
                        writeln!(
                            out,
                            "{}\t{}\t{}\t{}\t{}",
                            account.slug(),
                            account.provider.slug(),
                            model.id,
                            model.label,
                            model.efforts.join(",")
                        )?;
                    }
                }
            }
            out.flush()?;
            return Ok(());
        }
        Some(CliCommand::Mcp { json, account }) => {
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            let workspace = std::env::current_dir().ok();
            let mut engine = match args.engine {
                EngineKind::Live => live::spawn(LiveOptions {
                    data: paths.data.clone(),
                    adopt: adopt_defaults,
                    workspace,
                    scan_history: false,
                    startup_usage: false,
                    startup_spend: false,
                }),
                EngineKind::Fake => fake::spawn(FakeOptions {
                    fixture_root: workspace,
                    ..FakeOptions::default()
                }),
            };
            let snapshot = match timeout(Duration::from_secs(30), engine.events.recv()).await {
                Ok(Some(EngineEvent::Snapshot(snapshot))) => snapshot,
                Ok(Some(_)) => bail!("engine sent an unexpected startup event"),
                Ok(None) => bail!("engine stopped before startup completed"),
                Err(_) => bail!("engine startup timed out"),
            };
            let wanted = account
                .as_deref()
                .map(str::trim)
                .filter(|requested| !requested.is_empty())
                .map(str::to_ascii_lowercase);
            let account_matches = |account: &hl_core::Account| {
                wanted.as_ref().is_none_or(|wanted| {
                    account.slug() == *wanted
                        || account.display_name().eq_ignore_ascii_case(wanted)
                        || account.provider.slug() == *wanted
                })
            };
            if wanted.is_some() && !snapshot.accounts.iter().any(&account_matches) {
                bail!("no account matches {}", account.as_deref().unwrap());
            }
            let accounts: Vec<_> = snapshot
                .accounts
                .iter()
                .filter(|account| account_matches(account))
                .collect();
            let mut pending: std::collections::HashSet<AccountId> =
                accounts.iter().map(|account| account.id).collect();
            let mut statuses = std::collections::HashMap::new();
            engine
                .commands
                .send(EngineCommand::RefreshMcp { account: None })?;
            let deadline = Instant::now() + Duration::from_secs(10);
            while !pending.is_empty() {
                let now = Instant::now();
                if now >= deadline {
                    bail!("MCP status timed out");
                }
                match timeout(deadline - now, engine.events.recv()).await {
                    Ok(Some(EngineEvent::McpStatus { account, servers })) => {
                        if pending.remove(&account) {
                            statuses.insert(account, servers);
                        }
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => bail!("engine stopped while checking MCP status"),
                    Err(_) => bail!("MCP status timed out"),
                }
            }
            let _ = engine.commands.send(EngineCommand::Shutdown);
            let stdout = std::io::stdout();
            let mut out = std::io::BufWriter::new(stdout.lock());
            use std::io::Write;
            let state_text = |state: &McpState| match state {
                McpState::Connected => "connected".into(),
                McpState::Unverified => "unverified".into(),
                McpState::Disconnected => "disconnected".into(),
                McpState::NeedsAuth => "needs-auth".into(),
                McpState::Error(error) => format!("error:{error}"),
            };
            for account in accounts {
                let servers = statuses.get(&account.id).cloned().unwrap_or_default();
                if json {
                    let servers: Vec<_> = servers
                        .iter()
                        .map(|server| {
                            serde_json::json!({
                                "name": server.name,
                                "transport": server.transport,
                                "state": state_text(&server.state),
                                "tools": server.tools,
                            })
                        })
                        .collect();
                    serde_json::to_writer(
                        &mut out,
                        &serde_json::json!({
                            "account": account.slug(),
                            "provider": account.provider.slug(),
                            "display_name": account.display_name(),
                            "servers": servers,
                        }),
                    )?;
                    out.write_all(
                        b"
",
                    )?;
                } else if servers.is_empty() {
                    writeln!(
                        out,
                        "{}	{}	-	-	no-servers	-",
                        terminal_safe(&account.slug()),
                        terminal_safe(account.provider.slug())
                    )?;
                } else {
                    for server in servers {
                        writeln!(
                            out,
                            "{}	{}	{}	{}	{}	{}",
                            terminal_safe(&account.slug()),
                            terminal_safe(account.provider.slug()),
                            terminal_safe(&server.name),
                            terminal_safe(&server.transport),
                            terminal_safe(&state_text(&server.state)),
                            terminal_safe(&server.tools.join(","))
                        )?;
                    }
                }
            }
            out.flush()?;
            return Ok(());
        }
        Some(CliCommand::Usage {
            json,
            account,
            spend: include_spend,
        }) => {
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            let workspace = std::env::current_dir().ok();
            let mut engine = match args.engine {
                EngineKind::Live => live::spawn(LiveOptions {
                    data: paths.data.clone(),
                    adopt: adopt_defaults,
                    workspace,
                    scan_history: false,
                    startup_usage: false,
                    startup_spend: false,
                }),
                EngineKind::Fake => fake::spawn(FakeOptions {
                    fixture_root: workspace,
                    ..FakeOptions::default()
                }),
            };
            let snapshot = match timeout(Duration::from_secs(30), engine.events.recv()).await {
                Ok(Some(EngineEvent::Snapshot(snapshot))) => snapshot,
                Ok(Some(_)) => bail!("engine sent an unexpected startup event"),
                Ok(None) => bail!("engine stopped before startup completed"),
                Err(_) => bail!("engine startup timed out"),
            };
            let wanted = account
                .as_deref()
                .map(str::trim)
                .filter(|requested| !requested.is_empty())
                .map(str::to_ascii_lowercase);
            let account_matches = |account: &hl_core::Account| {
                wanted.as_ref().is_none_or(|wanted| {
                    account.slug() == *wanted
                        || account.display_name().eq_ignore_ascii_case(wanted)
                        || account.provider.slug() == *wanted
                })
            };
            if wanted.is_some() && !snapshot.accounts.iter().any(&account_matches) {
                bail!("no account matches {}", account.as_deref().unwrap());
            }
            let accounts: Vec<_> = snapshot
                .accounts
                .iter()
                .filter(|account| account_matches(account))
                .collect();
            if accounts.len() == snapshot.accounts.len() {
                engine
                    .commands
                    .send(EngineCommand::RefreshUsage { account: None })?;
            } else {
                for account in &accounts {
                    engine.commands.send(EngineCommand::RefreshUsage {
                        account: Some(account.id),
                    })?;
                }
            }
            let mut usage: std::collections::HashMap<AccountId, UsageState> =
                snapshot.usage.iter().cloned().collect();
            let mut pending: std::collections::HashSet<AccountId> = accounts
                .iter()
                .filter_map(|account| {
                    usage
                        .get(&account.id)
                        .is_none_or(checking)
                        .then_some(account.id)
                })
                .collect();
            let deadline = Instant::now() + Duration::from_secs(30);
            let collect_spend = include_spend
                && accounts.iter().any(|account| {
                    !matches!(account.provider, ProviderId::Devin | ProviderId::Cursor)
                });
            let spend_deadline = Instant::now() + Duration::from_secs(10);
            let mut spend_complete = !collect_spend;
            let mut token_spend = std::collections::HashMap::new();
            if collect_spend {
                let target = (accounts.len() == 1).then_some(accounts[0].id);
                engine
                    .commands
                    .send(EngineCommand::RefreshTokenSpend { account: target })?;
            }
            loop {
                let now = Instant::now();
                let waiting_for_spend = !spend_complete && now < spend_deadline;
                if pending.is_empty() && !waiting_for_spend {
                    break;
                }
                if now >= deadline && !pending.is_empty() {
                    for account in pending.drain() {
                        usage.insert(
                            account,
                            UsageState::Unavailable("Usage check timed out".into()),
                        );
                    }
                    continue;
                }
                match timeout(Duration::from_millis(100), engine.events.recv()).await {
                    Ok(Some(EngineEvent::Usage { account, state })) => {
                        pending.remove(&account);
                        usage.insert(account, state);
                    }
                    Ok(Some(EngineEvent::TokenSpend { account, spend })) => {
                        token_spend.insert(account, spend);
                    }
                    Ok(Some(EngineEvent::TokenSpendComplete)) => {
                        spend_complete = true;
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => bail!("engine stopped while checking usage"),
                    Err(_) => {}
                }
            }
            let spend_timed_out = collect_spend && !spend_complete;
            let _ = engine.commands.send(EngineCommand::Shutdown);
            if spend_timed_out {
                bail!("token spend scan timed out after 10 seconds");
            }
            let stdout = std::io::stdout();
            let mut out = std::io::BufWriter::new(stdout.lock());
            use std::io::Write;
            for account in accounts {
                let state = usage
                    .get(&account.id)
                    .cloned()
                    .unwrap_or_else(|| UsageState::Unavailable("Usage unavailable".into()));
                if json {
                    let (state_name, as_of, error) = match &state {
                        UsageState::Fresh(_) => ("fresh", None, None),
                        UsageState::Stale { as_of, .. } => ("stale", Some(as_of), None),
                        UsageState::Unavailable(error) => ("unavailable", None, Some(error)),
                        UsageState::SignedOut => ("signed_out", None, None),
                    };
                    let windows: Vec<_> = state
                        .windows()
                        .iter()
                        .map(|window| {
                            serde_json::json!({
                                "label": window.label,
                                "used_pct": window.used_pct,
                                "resets_at": window.resets_at,
                            })
                        })
                        .collect();
                    let mut row = serde_json::json!({
                        "account": account.slug(),
                        "provider": account.provider.slug(),
                        "display_name": account.display_name(),
                        "state": state_name,
                        "windows": windows,
                        "as_of": as_of,
                        "error": error,
                    });
                    if include_spend {
                        let spend = token_spend.get(&account.id);
                        row.as_object_mut().unwrap().insert(
                            "tokens".into(),
                            serde_json::json!({
                                "five_hours": spend.map(|spend| spend.five_hours),
                                "week": spend.map(|spend| spend.week),
                            }),
                        );
                    }
                    serde_json::to_writer(&mut out, &row)?;
                    out.write_all(b"\n")?;
                } else {
                    let state_name = match &state {
                        UsageState::Fresh(_) => "fresh",
                        UsageState::Stale { .. } => "stale",
                        UsageState::Unavailable(_) => "unavailable",
                        UsageState::SignedOut => "signed_out",
                    };
                    let windows = state
                        .windows()
                        .iter()
                        .map(|window| {
                            let reset = window
                                .resets_at
                                .map(|time| format!(" resets={time}"))
                                .unwrap_or_default();
                            format!("{}={:.1}%{}", window.label, window.used_pct, reset)
                        })
                        .collect::<Vec<_>>()
                        .join(";");
                    let detail = match &state {
                        UsageState::Unavailable(error) => error.clone(),
                        _ => windows,
                    };
                    if include_spend {
                        let tokens = token_spend.get(&account.id).map_or_else(
                            || "tokens_5h=-;tokens_7d=-".into(),
                            |spend| {
                                format!("tokens_5h={};tokens_7d={}", spend.five_hours, spend.week)
                            },
                        );
                        writeln!(
                            out,
                            "{}\t{}\t{}\t{}\t{}",
                            account.slug(),
                            account.provider.slug(),
                            state_name,
                            detail,
                            tokens
                        )?;
                    } else {
                        writeln!(
                            out,
                            "{}\t{}\t{}\t{}",
                            account.slug(),
                            account.provider.slug(),
                            state_name,
                            detail
                        )?;
                    }
                }
            }
            out.flush()?;
            return Ok(());
        }
        Some(CliCommand::Archive { session }) => {
            return run_set_archived(
                args.engine,
                args.config_dir,
                args.data_dir,
                args.home,
                adopt_defaults,
                &session,
                true,
            )
            .await;
        }
        Some(CliCommand::Unarchive { session }) => {
            return run_set_archived(
                args.engine,
                args.config_dir,
                args.data_dir,
                args.home,
                adopt_defaults,
                &session,
                false,
            )
            .await;
        }
        Some(CliCommand::ExportAll {
            output_dir,
            sessions,
            format,
            archived,
            account,
            project,
            json,
            jobs,
            since,
            limit,
        }) => {
            if !(1..=32).contains(&jobs) {
                bail!("--jobs must be between 1 and 32");
            }
            let since = since
                .as_deref()
                .map(parse_since)
                .transpose()
                .map_err(|error| eyre!("invalid --since: {error}"))?;
            if limit == Some(0) {
                bail!("--limit must be at least 1");
            }
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            let workspace = std::env::current_dir().ok();
            let mut engine = match args.engine {
                EngineKind::Live => live::spawn(LiveOptions {
                    data: paths.data.clone(),
                    adopt: adopt_defaults,
                    workspace,
                    scan_history: true,
                    startup_usage: false,
                    startup_spend: false,
                }),
                EngineKind::Fake => fake::spawn(FakeOptions {
                    fixture_root: workspace,
                    ..FakeOptions::default()
                }),
            };
            let snapshot = match timeout(Duration::from_secs(30), engine.events.recv()).await {
                Ok(Some(EngineEvent::Snapshot(snapshot))) => snapshot,
                Ok(Some(_)) => bail!("engine sent an unexpected startup event"),
                Ok(None) => bail!("engine stopped before startup completed"),
                Err(_) => bail!("engine startup timed out"),
            };
            let wanted_accounts: std::collections::HashSet<hl_core::AccountId> = account
                .as_deref()
                .map(|wanted| {
                    snapshot
                        .accounts
                        .iter()
                        .filter(|account| {
                            account.slug().eq_ignore_ascii_case(wanted)
                                || account.provider.slug().eq_ignore_ascii_case(wanted)
                        })
                        .map(|account| account.id)
                        .collect()
                })
                .unwrap_or_default();
            if let Some(account) = &account
                && wanted_accounts.is_empty()
            {
                let _ = engine.commands.send(EngineCommand::Shutdown);
                bail!("no account matches {account}");
            }
            let wanted_projects: std::collections::HashSet<hl_core::ProjectId> = project
                .as_deref()
                .map(|wanted| {
                    let wanted_path = std::path::Path::new(wanted)
                        .canonicalize()
                        .unwrap_or_else(|_| std::path::PathBuf::from(wanted));
                    snapshot
                        .projects
                        .iter()
                        .filter(|project| {
                            project_id_matches(project, wanted)
                                || project.name.eq_ignore_ascii_case(wanted)
                                || hl_core::paths::equivalent(&project.root, &wanted_path)
                        })
                        .map(|project| project.id)
                        .collect()
                })
                .unwrap_or_default();
            if let Some(project) = &project
                && wanted_projects.is_empty()
            {
                let _ = engine.commands.send(EngineCommand::Shutdown);
                bail!("no project matches {project}");
            }
            let wanted: std::collections::HashSet<SessionId> = sessions
                .iter()
                .map(|session| {
                    session
                        .parse::<SessionId>()
                        .map_err(|_| eyre!("invalid session id {session}"))
                })
                .collect::<Result<_>>()?;
            if let Some(missing) = wanted
                .iter()
                .find(|id| !snapshot.sessions.iter().any(|session| session.id == **id))
            {
                let _ = engine.commands.send(EngineCommand::Shutdown);
                bail!("no session matches {missing}");
            }
            let selected: Vec<_> = snapshot
                .sessions
                .iter()
                .filter(|session| !wanted.is_empty() || archived || !session.archived)
                .filter(|session| wanted.is_empty() || wanted.contains(&session.id))
                .filter(|session| {
                    wanted_accounts.is_empty() || wanted_accounts.contains(&session.account)
                })
                .filter(|session| {
                    wanted_projects.is_empty() || wanted_projects.contains(&session.project)
                })
                .cloned()
                .collect();
            let mut selected = selected;
            selected.sort_by_key(|session| (std::cmp::Reverse(session.updated_at), session.id));
            if let Some(since) = since {
                selected.retain(|session| session.updated_at >= since);
            }
            if let Some(limit) = limit {
                selected.truncate(limit);
            }
            std::fs::create_dir_all(&output_dir)?;
            let format = format.unwrap_or(export::ExportFormat::Markdown);
            let mut results = std::collections::HashMap::new();
            let mut queue = std::collections::VecDeque::new();
            let cached: Vec<_> = selected
                .par_iter()
                .map(|meta| {
                    let key = export_cache_key(meta, format.name());
                    let path = output_dir.join(export::filename(&meta.title, meta.id, format));
                    let Some(result) = copy_export_cache(&paths.data, &key, &path) else {
                        return (meta.clone(), None);
                    };
                    let result = result.map(|bytes| (path, bytes as usize));
                    (meta.clone(), Some(result))
                })
                .collect();
            for (meta, result) in cached {
                match result {
                    Some(Ok((path, bytes))) => {
                        results.insert(meta.id, (path, bytes));
                    }
                    Some(Err(error)) => return Err(error.into()),
                    None => queue.push_back(meta),
                }
            }
            // Export renderers do not display tool payload contents.
            let tool_content = false;
            let mut pending = std::collections::HashMap::new();
            let (rendered_tx, rendered_rx) = std::sync::mpsc::channel::<(
                SessionId,
                Result<(std::path::PathBuf, usize), String>,
            )>();
            let mut rendered_pending = 0usize;
            let batch_len = jobs.max(1) * 2;
            let mut sessions = Vec::new();
            for _ in 0..batch_len {
                let Some(meta) = queue.pop_front() else { break };
                sessions.push(meta.id);
                pending.insert(meta.id, meta);
            }
            if !sessions.is_empty() {
                engine.commands.send(EngineCommand::LoadHistoryBatch {
                    sessions,
                    tool_content,
                })?;
            }
            while !pending.is_empty() {
                match timeout(Duration::from_secs(30), engine.events.recv()).await {
                    Ok(Some(EngineEvent::History {
                        session, events, ..
                    })) => {
                        let Some(meta) = pending.remove(&session) else {
                            continue;
                        };
                        while let Ok((session, result)) = rendered_rx.try_recv() {
                            let (path, bytes) = result.map_err(|error| eyre!(error))?;
                            results.insert(session, (path, bytes));
                            rendered_pending -= 1;
                        }
                        if rendered_pending >= jobs.min(4) {
                            let (session, result) = rendered_rx
                                .recv()
                                .map_err(|_| eyre!("export rendering stopped"))?;
                            let (path, bytes) = result.map_err(|error| eyre!(error))?;
                            results.insert(session, (path, bytes));
                            rendered_pending -= 1;
                        }
                        let rendered_tx = rendered_tx.clone();
                        let data = paths.data.clone();
                        let output_dir = output_dir.clone();
                        rayon::spawn(move || {
                            let result =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    let key = export_cache_key(&meta, format.name());
                                    let path = output_dir.join(export::filename(
                                        &meta.title,
                                        session,
                                        format,
                                    ));
                                    if matches!(format, export::ExportFormat::Jsonl) {
                                        let file = std::fs::File::create(&path)
                                            .map_err(|error| error.to_string())?;
                                        let mut writer = std::io::BufWriter::new(file);
                                        export::write_jsonl_as_owned(
                                            events,
                                            &meta.title,
                                            Some(&meta.cwd),
                                            &mut writer,
                                        )
                                        .map_err(|error| error.to_string())?;
                                        use std::io::Write;
                                        writer.flush().map_err(|error| error.to_string())?;
                                        drop(writer);
                                        write_export_cache_file(&data, &key, &path);
                                        let bytes = std::fs::metadata(&path)
                                            .map_err(|error| error.to_string())?
                                            .len()
                                            as usize;
                                        Ok((path, bytes))
                                    } else {
                                        let content = export::content_as_owned(
                                            events,
                                            &meta.title,
                                            Some(&meta.cwd),
                                            format,
                                        );
                                        write_export_cache(&data, &key, &content);
                                        let bytes = content.len();
                                        std::fs::write(&path, content)
                                            .map(|()| (path, bytes))
                                            .map_err(|error| error.to_string())
                                    }
                                }))
                                .unwrap_or_else(|_| Err("export rendering panicked".into()));
                            let _ = rendered_tx.send((session, result));
                        });
                        rendered_pending += 1;
                        if pending.is_empty() && !queue.is_empty() {
                            let mut sessions = Vec::new();
                            for _ in 0..batch_len {
                                let Some(meta) = queue.pop_front() else { break };
                                sessions.push(meta.id);
                                pending.insert(meta.id, meta);
                            }
                            engine.commands.send(EngineCommand::LoadHistoryBatch {
                                sessions,
                                tool_content,
                            })?;
                        }
                    }
                    Ok(Some(EngineEvent::HistoryError { session, error })) => {
                        pending.remove(&session);
                        bail!("exporting sessions failed: {error}");
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => bail!("engine stopped while exporting sessions"),
                    Err(_) => bail!("exporting sessions timed out"),
                }
            }
            drop(rendered_tx);
            while rendered_pending > 0 {
                let (session, result) = rendered_rx
                    .recv()
                    .map_err(|_| eyre!("export rendering stopped"))?;
                let (path, bytes) = result.map_err(|error| eyre!(error))?;
                results.insert(session, (path, bytes));
                rendered_pending -= 1;
            }
            let _ = engine.commands.send(EngineCommand::Shutdown);
            prune_cache_files(&paths.data.join("export-cache"), 256);
            let stdout = std::io::stdout();
            let mut out = std::io::BufWriter::new(stdout.lock());
            use std::io::Write;
            for meta in &selected {
                let Some((path, bytes)) = results.get(&meta.id) else {
                    continue;
                };
                if json {
                    let row = serde_json::json!({
                        "session": meta.id,
                        "title": meta.title,
                        "path": path,
                        "format": format.name(),
                        "bytes": bytes,
                    });
                    serde_json::to_writer(&mut out, &row)?;
                    out.write_all(b"\n")?;
                } else {
                    writeln!(out, "{}\t{}", meta.id, path.display())?;
                }
            }
            out.flush()?;
            return Ok(());
        }
        Some(CliCommand::Delete { session }) => {
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            return delete_session(paths, args.engine, adopt_defaults, &session).await;
        }
        Some(CliCommand::Export {
            session,
            output,
            format,
        }) => {
            let last = session == "@last";
            let session = (!last)
                .then(|| {
                    session
                        .parse::<SessionId>()
                        .map_err(|_| eyre!("invalid session id {session}"))
                })
                .transpose()?;
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            let workspace = std::env::current_dir().ok();
            let mut engine = match args.engine {
                EngineKind::Live => live::spawn(LiveOptions {
                    data: paths.data.clone(),
                    adopt: adopt_defaults,
                    workspace,
                    scan_history: true,
                    startup_usage: false,
                    startup_spend: false,
                }),
                EngineKind::Fake => fake::spawn(FakeOptions {
                    fixture_root: workspace,
                    ..FakeOptions::default()
                }),
            };
            let snapshot = match timeout(Duration::from_secs(30), engine.events.recv()).await {
                Ok(Some(EngineEvent::Snapshot(snapshot))) => snapshot,
                Ok(Some(_)) => bail!("engine sent an unexpected startup event"),
                Ok(None) => bail!("engine stopped before startup completed"),
                Err(_) => bail!("engine startup timed out"),
            };
            let meta = if last {
                snapshot.sessions.iter().max_by_key(|meta| meta.updated_at)
            } else {
                snapshot
                    .sessions
                    .iter()
                    .find(|meta| Some(meta.id) == session)
            };
            let Some(meta) = meta else {
                let _ = engine.commands.send(EngineCommand::Shutdown);
                if last {
                    bail!("no sessions are available to export");
                }
                bail!("no session matches {}", session.unwrap());
            };
            let meta = meta.clone();
            let format = format.unwrap_or_else(|| export::ExportFormat::from_path(&output));
            let key = export_cache_key(&meta, format.name());
            let content = if let Some(content) = read_export_cache(&paths.data, &key) {
                content
            } else {
                engine.commands.send(EngineCommand::LoadHistoryUncached {
                    session: meta.id,
                    tool_content: false,
                })?;
                let events = loop {
                    let next = timeout(Duration::from_secs(30), engine.events.recv()).await;
                    match next {
                        Ok(Some(EngineEvent::History {
                            session: id,
                            events,
                            ..
                        })) if id == meta.id => break events,
                        Ok(Some(EngineEvent::HistoryError { session: id, error }))
                            if id == meta.id =>
                        {
                            bail!("failed to load history for {id}: {error}");
                        }
                        Ok(Some(_)) => {}
                        Ok(None) => bail!("engine stopped while loading the session"),
                        Err(_) => bail!("loading the session timed out"),
                    }
                };
                let content =
                    export::content_as_owned(events, &meta.title, Some(&meta.cwd), format);
                write_export_cache(&paths.data, &key, &content);
                prune_cache_files(&paths.data.join("export-cache"), 256);
                content
            };
            let _ = engine.commands.send(EngineCommand::Shutdown);
            if output.as_os_str() == "-" {
                print!("{content}");
            } else {
                if let Some(parent) = output.parent()
                    && !parent.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&output, content)?;
                println!("Exported {} to {}", meta.title, output.display());
            }
            return Ok(());
        }
        Some(CliCommand::Watch {
            path,
            prompt,
            debounce_ms,
            once,
            include_generated,
            ignore,
            session,
            account,
            model,
            effort,
            clear_model,
            clear_effort,
            permission,
            timeout,
            json,
        }) => {
            if prompt.trim().is_empty() {
                bail!("the prompt is empty");
            }
            let session = session
                .map(|value| {
                    value
                        .parse::<SessionId>()
                        .map_err(|_| eyre!("invalid session id {value}"))
                })
                .transpose()?;
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            let cwd = std::env::current_dir()?.canonicalize()?;
            let debounce = Duration::from_millis(debounce_ms);
            let mut watcher = watch::FsWatcher::watch(&path, include_generated, &ignore)?;
            loop {
                let changed = watcher.wait_for_change(debounce).await?;
                let prompt = watch::prompt_with_paths(&prompt, &changed);
                let engine = match args.engine {
                    EngineKind::Live => live::spawn(LiveOptions {
                        data: paths.data.clone(),
                        adopt: adopt_defaults,
                        workspace: Some(cwd.clone()),
                        scan_history: session.is_some(),
                        startup_usage: false,
                        startup_spend: false,
                    }),
                    EngineKind::Fake => fake::spawn(FakeOptions {
                        fixture_root: Some(cwd.clone()),
                        ..FakeOptions::default()
                    }),
                };
                let result = headless::run(
                    engine,
                    headless::ExecOptions {
                        cwd: cwd.clone(),
                        prompt,
                        attachments: Vec::new(),
                        session,
                        last: false,
                        fork: None,
                        require_local_session_cwd: false,
                        worktree: false,
                        branch: None,
                        account: account.clone(),
                        model: model.clone(),
                        effort: effort.clone(),
                        clear_model,
                        clear_effort,
                        permission,
                        timeout_seconds: timeout,
                        output_last_message: None,
                        json,
                        prefs_path: paths.prefs(),
                        remote_repository: None,
                    },
                    None,
                )
                .await;
                match result {
                    Ok(code) if once => std::process::exit(code),
                    Ok(code) if code != 0 => {
                        eprintln!("watched prompt exited with status {code}; continuing to watch");
                    }
                    Ok(_) => {}
                    Err(error) if once => return Err(error),
                    Err(error) => {
                        eprintln!("watched prompt failed: {error}; continuing to watch");
                    }
                }
            }
        }
        Some(CliCommand::Exec {
            prompt,
            session,
            jobs,
            last,
            fork,
            require_local_session_cwd,
            worktree,
            branch,
            account,
            cwd,
            model,
            effort,
            clear_model,
            clear_effort,
            permission,
            timeout,
            output_last_message,
            json,
            node,
            mut placement,
            image,
            file,
            inherited_pool_slot_fd,
        }) => {
            #[cfg(not(unix))]
            let _ = inherited_pool_slot_fd;
            #[cfg(unix)]
            if let Some(descriptor) = inherited_pool_slot_fd {
                automation::adopt_pool_slot_fd(descriptor);
            }
            let prepared = async {
                let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
                let prompt = if prompt == "-" {
                    read_stdin_prompt(timeout, json).await?
                } else {
                    prompt
                };
                if prompt.trim().is_empty() {
                    bail!("the prompt is empty");
                }
                let parse_session = |value: String| {
                    value
                        .parse::<SessionId>()
                        .map_err(|_| eyre!("invalid session id {value}"))
                };
                let sessions = session
                    .into_iter()
                    .map(parse_session)
                    .collect::<Result<Vec<_>, _>>()?;
                let fork = fork.map(parse_session).transpose()?;
                if jobs == 0 {
                    bail!("--jobs must be at least 1");
                }
                if jobs > 1 && sessions.len() > 1 && !json {
                    bail!("--jobs requires --json so concurrent events remain machine-readable");
                }
                if sessions.len() > 1 && output_last_message.is_some() {
                    bail!("--output-last-message cannot be shared by multiple --session targets");
                }
                if (!sessions.is_empty() || last || fork.is_some()) && cwd.is_some() {
                    bail!("--cwd cannot be used with --session, --last, or --fork; the existing session keeps its working directory");
                }
                if fork.is_some() && (!sessions.is_empty() || last) {
                    bail!("--fork cannot be used with --session or --last");
                }
                if require_local_session_cwd && sessions.is_empty() && !last && fork.is_none() {
                    bail!("--require-local-session-cwd requires --session, --last, or --fork");
                }
                if worktree && (!sessions.is_empty() || last || fork.is_some()) {
                    bail!("--worktree cannot be used with --session, --last, or --fork");
                }
                if branch.is_some() && !worktree {
                    bail!("--branch requires --worktree");
                }
                let cwd = cwd.unwrap_or(std::env::current_dir()?).canonicalize()?;
                if !cwd.is_dir() {
                    bail!("{} is not a folder", cwd.display());
                }
                let attachments = headless::load_attachments(&image, &file)?;
                Ok((paths, prompt, attachments, cwd, sessions, last, fork))
            }
            .await;
            let (paths, prompt, attachments, cwd, sessions, last, fork) = match prepared {
                Ok(prepared) => prepared,
                Err(report) if json => {
                    let code = headless::emit_result(None, "", Some(&report.to_string()), None)?;
                    std::process::exit(code);
                }
                Err(report) => return Err(report),
            };
            let scan_history = !sessions.is_empty() || last || fork.is_some();
            if matches!(node.as_deref(), Some("auto"))
                || (node.is_none() && !placement.is_default())
            {
                daemon::infer_account_placement(
                    paths.data.clone(),
                    adopt_defaults,
                    &mut placement,
                    account.as_deref(),
                )?;
            }
            let engine_server = match node.as_deref() {
                Some(_) if args.engine_server.is_some() => {
                    bail!("--node cannot be used with --engine-server")
                }
                Some("auto") => Some(
                    daemon::choose_node_endpoint_for_workload(&paths, adopt_defaults, &placement)
                        .await?
                        .endpoint,
                ),
                Some(node) if placement.is_default() => {
                    Some(daemon::remote_node_endpoint(&paths, node))
                }
                Some(_) => bail!("placement constraints require --node auto"),
                None if !placement.is_default() => Some(
                    daemon::choose_node_endpoint_for_workload(&paths, adopt_defaults, &placement)
                        .await?
                        .endpoint,
                ),
                None => args.engine_server.clone(),
            };
            let remote_engine = if let Some(endpoint) = engine_server {
                if !matches!(args.engine, EngineKind::Live) {
                    bail!("remote execution requires the live engine");
                }
                Some(
                    remote_client_options(
                        &paths,
                        endpoint,
                        args.engine_token.clone(),
                        "hyperlattice-exec".into(),
                    )
                    .await?,
                )
            } else {
                None
            };
            let spawn_engine = || {
                if let Some(options) = remote_engine.clone() {
                    return (hl_engine::remote::connect_remote(options), None);
                }
                match args.engine {
                    EngineKind::Live => {
                        let (engine, completion) = live::spawn_headless(LiveOptions {
                            data: paths.data.clone(),
                            adopt: adopt_defaults,
                            workspace: Some(cwd.clone()),
                            scan_history,
                            startup_usage: false,
                            startup_spend: false,
                        });
                        (engine, Some(completion))
                    }
                    EngineKind::Fake => (
                        fake::spawn(FakeOptions {
                            fixture_root: Some(cwd.clone()),
                            ..FakeOptions::default()
                        }),
                        None,
                    ),
                }
            };
            let options_for = |session| headless::ExecOptions {
                cwd: cwd.clone(),
                prompt: prompt.clone(),
                attachments: attachments.clone(),
                session,
                last,
                fork,
                require_local_session_cwd,
                worktree,
                branch: branch.clone(),
                account: account.clone(),
                model: model.clone(),
                effort: effort.clone(),
                clear_model,
                clear_effort,
                permission,
                timeout_seconds: timeout,
                output_last_message: output_last_message.clone(),
                json,
                prefs_path: paths.prefs(),
                remote_repository: remote_engine.as_ref().map(|_| {
                    placement.repository.clone().unwrap_or_else(|| {
                        cwd.file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_default()
                    })
                }),
            };
            if sessions.len() <= 1 {
                let (engine, completion) = spawn_engine();
                let code =
                    headless::run(engine, options_for(sessions.first().copied()), completion)
                        .await?;
                std::process::exit(code);
            }
            let mut worst_code = 0;
            if jobs == 1 {
                for session in sessions {
                    if !json {
                        println!("==> {session} <==");
                    }
                    let (engine, completion) = spawn_engine();
                    match headless::run(engine, options_for(Some(session)), completion).await {
                        Ok(code) => worst_code = worst_code.max(code),
                        Err(error) => {
                            worst_code = worst_code.max(1);
                            eprintln!("{session}: {error}");
                        }
                    }
                }
            } else {
                let mut runs = Vec::new();
                for chunk in sessions.chunks(jobs) {
                    runs.extend(
                        futures_util::future::join_all(chunk.iter().map(|session| async {
                            (*session, {
                                let (engine, completion) = spawn_engine();
                                headless::run(engine, options_for(Some(*session)), completion).await
                            })
                        }))
                        .await,
                    );
                }
                for (session, result) in runs {
                    match result {
                        Ok(code) => worst_code = worst_code.max(code),
                        Err(error) => {
                            worst_code = worst_code.max(1);
                            eprintln!("{session}: {error}");
                        }
                    }
                }
            }
            std::process::exit(worst_code);
        }
        Some(CliCommand::Open { .. }) | None => {}
    }
    if !stdin().is_terminal() || !stdout().is_terminal() {
        bail!("Hyperlattice requires an interactive terminal. Run it directly from your shell.");
    }
    let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
    if let Err(error) = settings_transfer::recover_incomplete_import(&paths) {
        eprintln!("Could not recover the interrupted settings import: {error}");
    }
    if default_paths
        && live_engine
        && let Some(report) = guided_setup_report(&paths, adopt_defaults)
    {
        eprintln!("No signed-in agent accounts were found. Starting guided setup first.");
        setup::run_with_report(
            paths.clone(),
            adopt_defaults,
            setup::RunOptions {
                check_only: false,
                json: false,
                install: false,
                strict: false,
                pause_before_launch: true,
            },
            report,
        )?;
    }
    runtime::install_panic_hook();

    let launch = launch_dir(std::env::current_dir().ok());
    if let Launch::Home {
        home: Some(home), ..
    } = &launch
    {
        std::env::set_current_dir(home)?;
    }
    let workspace = launch.dir().map(PathBuf::from);
    let engine_server = args.engine_server.clone();
    let engine_token = args.engine_token.clone();
    let engine_token_unavailable = engine_server.as_deref().is_some_and(|endpoint| {
        engine_token_unavailable(
            endpoint,
            engine_token.as_deref(),
            std::env::var("HYPERLATTICE_ENGINE_TOKEN").ok().as_deref(),
            daemon::token_for_endpoint(&paths, endpoint).as_deref(),
        )
    });
    let remote_engine = if let Some(endpoint) = args.engine_server {
        if !matches!(args.engine, EngineKind::Live) {
            bail!("--engine-server requires the live engine");
        }
        Some(hl_engine::remote::connect_remote(
            remote_client_options(&paths, endpoint, engine_token, "hyperlattice-tui".into())
                .await?,
        ))
    } else {
        None
    };
    let (engine, live) = if let Some(engine) = remote_engine {
        (engine, true)
    } else {
        match args.engine {
            EngineKind::Live => (
                live::spawn(LiveOptions {
                    data: paths.data.clone(),
                    adopt: adopt_defaults,
                    workspace,
                    scan_history: true,
                    startup_usage: true,
                    startup_spend: true,
                }),
                true,
            ),
            EngineKind::Fake => (
                fake::spawn(FakeOptions {
                    fixture_root: workspace,
                    ..FakeOptions::default()
                }),
                false,
            ),
        }
    };
    let (copy_config_path, copy_data_path) = copied_path_flags(
        config_arg,
        data_arg,
        home_arg,
        std::env::var_os("HYPERLATTICE_CONFIG_DIR").is_some(),
        std::env::var_os("HYPERLATTICE_DATA_DIR").is_some(),
        std::env::var_os("HYPERLATTICE_HOME").is_some(),
    );
    let open_command = hyperlattice::app::OpenCommandContext {
        config_dir: copy_config_path.then(|| absolute_cli_path(&paths.config)),
        data_dir: copy_data_path.then(|| absolute_cli_path(&paths.data)),
        engine_server,
        engine_token_unavailable,
    };
    runtime::run(engine, paths, live, launch, requested_session, open_command).await
}

#[derive(serde::Deserialize, serde::Serialize)]
struct SessionSearchCache {
    version: u32,
    matches: std::collections::BTreeMap<String, usize>,
}

fn transcript_snippet(events: &[hl_core::AgentEvent], query: &str) -> Option<String> {
    events
        .iter()
        .map(hl_core::event_search_text)
        .find_map(|text| snippet_at(&text, query))
}

fn snippet_at(text: &str, query: &str) -> Option<String> {
    let query = fold_search_text(query);
    let (at, end) = folded_search_range(text, &query)?;
    let bytes = text.as_bytes();
    let line_start = memchr::memrchr(b'\n', &bytes[..at]).map_or(0, |index| index + 1);
    let line_end = memchr::memchr(b'\n', &bytes[end..]).map_or(text.len(), |index| end + index);
    let mut start = at.saturating_sub(48).max(line_start);
    while !text.is_char_boundary(start) {
        start -= 1;
    }
    let mut stop = (end + 48).min(line_end);
    while !text.is_char_boundary(stop) {
        stop += 1;
    }
    let body: String = text[start..stop]
        .chars()
        .map(|ch| {
            if ch.is_whitespace() {
                ' '
            } else if ch.is_control() {
                '\u{fffd}'
            } else {
                ch
            }
        })
        .collect();
    let body = body.trim();
    Some(match (start > line_start, stop < line_end) {
        (true, true) => format!("…{body}…"),
        (true, false) => format!("…{body}"),
        (false, true) => format!("{body}…"),
        (false, false) => body.to_owned(),
    })
}

fn session_search_cache_key(query: &str, sessions: &[&SessionMeta], engine: EngineKind) -> String {
    let mut hash = Sha256::new();
    hash.update(b"hyperlattice-session-search-v3\0");
    hash.update(match engine {
        EngineKind::Live => b"live\0".as_slice(),
        EngineKind::Fake => b"fake\0".as_slice(),
    });
    hash.update(query.as_bytes());
    hash.update([0]);
    let mut sessions = sessions.to_vec();
    sessions.sort_unstable_by_key(|session| session.id);
    for session in sessions {
        hash.update(session.id.to_string().as_bytes());
        hash.update([0]);
        hash.update(session.updated_at.timestamp().to_le_bytes());
        hash.update(session.updated_at.timestamp_subsec_nanos().to_le_bytes());
        hash.update(session.title.as_bytes());
        hash.update([0]);
    }
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn session_search_cache_path(data: &Path, key: &str) -> PathBuf {
    data.join("session-search").join(format!("{key}.json"))
}

fn read_session_search_cache(
    data: &Path,
    key: &str,
) -> Option<std::collections::HashMap<SessionId, usize>> {
    let text = std::fs::read_to_string(session_search_cache_path(data, key)).ok()?;
    let cache: SessionSearchCache = serde_json::from_str(&text).ok()?;
    if cache.version != 1 {
        return None;
    }
    cache
        .matches
        .into_iter()
        .map(|(id, matches)| id.parse::<SessionId>().ok().map(|id| (id, matches)))
        .collect()
}

fn write_session_search_cache(
    data: &Path,
    key: &str,
    matches: &std::collections::HashMap<SessionId, usize>,
) {
    let dir = data.join("session-search");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let cache = SessionSearchCache {
        version: 1,
        matches: matches
            .iter()
            .map(|(id, matches)| (id.to_string(), *matches))
            .collect(),
    };
    let Ok(mut file) = tempfile::NamedTempFile::new_in(&dir) else {
        return;
    };
    let written = {
        let mut writer = std::io::BufWriter::with_capacity(64 * 1024, &mut file);
        serde_json::to_writer(&mut writer, &cache).is_ok() && writer.flush().is_ok()
    };
    if !written || file.persist(session_search_cache_path(data, key)).is_err() {
        return;
    }
    let mut entries: Vec<_> = std::fs::read_dir(&dir)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, entry.path()))
        })
        .collect();
    entries.sort_unstable();
    for (_, path) in entries.iter().take(entries.len().saturating_sub(32)) {
        let _ = std::fs::remove_file(path);
    }
}

fn export_cache_key(meta: &SessionMeta, format: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(b"hyperlattice-export-v2\0");
    hash.update(meta.id.to_string().as_bytes());
    hash.update([0]);
    hash.update(meta.updated_at.timestamp().to_le_bytes());
    hash.update(meta.updated_at.timestamp_subsec_nanos().to_le_bytes());
    hash.update(meta.title.as_bytes());
    hash.update([0]);
    hash.update(meta.cwd.as_os_str().as_encoded_bytes());
    hash.update([0]);
    hash.update(format.as_bytes());
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn export_cache_path(data: &Path, key: &str) -> PathBuf {
    data.join("export-cache").join(key)
}

fn copy_export_cache(data: &Path, key: &str, output: &Path) -> Option<std::io::Result<u64>> {
    let source = export_cache_path(data, key);
    source.is_file().then(|| {
        let mut input = std::fs::File::open(source)?;
        let mut output_file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(output)?;
        std::io::copy(&mut input, &mut output_file)
    })
}

fn export_source_directory_is_shared(source: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        source
            .parent()
            .and_then(|parent| std::fs::metadata(parent).ok())
            .is_none_or(|metadata| metadata.permissions().mode() & 0o022 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = source;
        false
    }
}

fn write_export_cache_file(data: &Path, key: &str, source: &Path) {
    if export_source_directory_is_shared(source) {
        return;
    }
    let dir = data.join("export-cache");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let Ok(mut input) = std::fs::File::open(source) else {
        return;
    };
    let Ok(mut file) = tempfile::NamedTempFile::new_in(&dir) else {
        return;
    };
    if std::io::copy(&mut input, file.as_file_mut()).is_ok() {
        let _ = file.persist(export_cache_path(data, key));
    }
}

fn read_export_cache(data: &Path, key: &str) -> Option<String> {
    let bytes = std::fs::read(export_cache_path(data, key)).ok()?;
    String::from_utf8(bytes).ok()
}

fn write_export_cache(data: &Path, key: &str, content: &str) {
    let dir = data.join("export-cache");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let Ok(mut file) = tempfile::NamedTempFile::new_in(&dir) else {
        return;
    };
    if file.write_all(content.as_bytes()).is_ok() {
        let _ = file.persist(export_cache_path(data, key));
    }
}

fn prune_cache_files(dir: &Path, keep: usize) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, entry.path()))
        })
        .collect();
    entries.sort_unstable();
    for (_, path) in entries.iter().take(entries.len().saturating_sub(keep)) {
        let _ = std::fs::remove_file(path);
    }
}

fn parse_since(value: &str) -> std::result::Result<DateTime<Utc>, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("value cannot be empty".into());
    }
    if let Ok(time) = DateTime::parse_from_rfc3339(value) {
        return Ok(time.with_timezone(&Utc));
    }
    let Some(unit) = value.chars().next_back() else {
        return Err("value cannot be empty".into());
    };
    let number = &value[..value.len() - unit.len_utf8()];
    let amount: i64 = number
        .parse()
        .map_err(|_| "use an RFC3339 time or a relative age like 30m, 24h, or 7d".to_owned())?;
    if amount < 0 {
        return Err("relative age cannot be negative".into());
    }
    let duration = match unit {
        's' => chrono::Duration::try_seconds(amount),
        'm' => chrono::Duration::try_minutes(amount),
        'h' => chrono::Duration::try_hours(amount),
        'd' => chrono::Duration::try_days(amount),
        _ => return Err("relative age must end in s, m, h, or d".into()),
    }
    .ok_or_else(|| "relative age is too large".to_owned())?;
    Utc::now()
        .checked_sub_signed(duration)
        .ok_or_else(|| "relative age is too large".to_owned())
}

fn checking(state: &UsageState) -> bool {
    matches!(state, UsageState::Unavailable(reason) if reason == "Checking usage…")
}

fn guided_setup_report(paths: &Paths, adopt: bool) -> Option<setup::SetupReport> {
    let profiles = accounts::Profiles::load(paths.data.clone(), adopt);
    if profiles
        .accounts()
        .iter()
        .any(|record| profiles.credentials_present(record.id))
    {
        return None;
    }
    let report = setup::collect(paths, adopt);
    (!report.accounts.iter().any(|account| account.signed_in)).then_some(report)
}

fn backup_file(path: &Path, label: &str) -> Result<Option<PathBuf>> {
    if !path.exists() {
        return Ok(None);
    }
    let Some(file_name) = path.file_name() else {
        bail!("{label} path has no file name");
    };
    let mut backup_name = file_name.to_os_string();
    backup_name.push(".backup");
    let backup = (0..100)
        .map(|index| {
            if index == 0 {
                path.with_file_name(backup_name.clone())
            } else {
                let mut numbered = backup_name.clone();
                numbered.push(format!(".{index}"));
                path.with_file_name(numbered)
            }
        })
        .find(|path| !path.exists())
        .ok_or_else(|| eyre!("too many {label} backups"))?;
    std::fs::copy(path, &backup)?;
    eprintln!("Backed up the existing {label} to {}.", backup.display());
    Ok(Some(backup))
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let target = if path.is_symlink() {
        path.canonicalize().or_else(|_| {
            let target = std::fs::read_link(path)?;
            if target.is_absolute() {
                Ok::<PathBuf, std::io::Error>(target)
            } else {
                let parent = path.parent().ok_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::NotFound, "missing parent")
                })?;
                Ok::<PathBuf, std::io::Error>(parent.join(target))
            }
        })?
    } else {
        path.to_path_buf()
    };
    let parent = target.parent().ok_or_else(|| eyre!("path has no parent"))?;
    std::fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let permissions = std::fs::metadata(&target)
            .map(|metadata| metadata.permissions())
            .unwrap_or_else(|_| std::fs::Permissions::from_mode(0o644));
        file.as_file().set_permissions(permissions)?;
    }
    file.as_file().sync_all()?;
    file.persist(&target).map_err(|error| error.error)?;
    Ok(())
}

fn zsh_quote(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .replace('"', "\\\"")
        .replace('$', "\\$")
        .replace('`', "\\`")
}

fn zsh_completion_block(path: &Path) -> String {
    format!(
        "# >>> Hyperlattice completions >>>\nif (( ! ${{+functions[compdef]}} )); then\n  autoload -Uz compinit\n  compinit\nfi\nsource \"{}\"\n# <<< Hyperlattice completions <<<\n",
        zsh_quote(path)
    )
}

fn update_zsh_profile(profile: &Path, completion: &Path) -> Result<bool> {
    const BEGIN: &str = "# >>> Hyperlattice completions >>>";
    const END: &str = "# <<< Hyperlattice completions <<<";
    let block = zsh_completion_block(completion);
    let existing = match std::fs::read_to_string(profile) {
        Ok(existing) => existing,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    if existing.contains(&block) {
        return Ok(false);
    }
    let mut out = Vec::new();
    let mut lines = existing.lines();
    let mut replaced = false;
    while let Some(line) = lines.next() {
        if line != BEGIN {
            out.push(line.to_owned());
            continue;
        }
        if replaced {
            bail!(
                "multiple Hyperlattice completion blocks in {}",
                profile.display()
            );
        }
        out.extend(block.lines().map(str::to_owned));
        let mut closed = false;
        for following in lines.by_ref() {
            if following == END {
                closed = true;
                break;
            }
        }
        if !closed {
            bail!(
                "unfinished Hyperlattice completion block in {}",
                profile.display()
            );
        }
        replaced = true;
    }
    if !replaced {
        if !out.is_empty() && out.last().is_some_and(|line| !line.is_empty()) {
            out.push(String::new());
        }
        out.extend(block.lines().map(str::to_owned));
    }
    let mut updated = out.join("\n");
    updated.push('\n');
    if updated == existing {
        return Ok(false);
    }
    backup_file(profile, "shell profile")?;
    atomic_write(profile, updated.as_bytes())?;
    Ok(true)
}

fn install_completion(
    shell: clap_complete::Shell,
    completer: &'static dyn clap_complete::env::EnvCompleter,
) -> Result<()> {
    let Some(home) = std::env::var_os("HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::home_dir)
    else {
        bail!("home folder unavailable");
    };
    let xdg_data = std::env::var_os("XDG_DATA_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local").join("share"));
    let xdg_config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    let path = match shell {
        clap_complete::Shell::Bash => std::env::var_os("BASH_COMPLETION_USER_DIR")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| xdg_data.join("bash-completion"))
            .join("completions")
            .join("hyperlattice"),
        clap_complete::Shell::Fish => xdg_config
            .join("fish")
            .join("completions")
            .join("hyperlattice.fish"),
        clap_complete::Shell::Zsh => xdg_data
            .join("zsh")
            .join("site-functions")
            .join("_hyperlattice"),
        _ => bail!("automatic completion installation is available for bash, fish, and zsh"),
    };
    let mut registration = Vec::new();
    completer.write_registration(
        "COMPLETE",
        "hyperlattice",
        "hyperlattice",
        "hyperlattice",
        &mut registration,
    )?;
    if let Ok(existing) = std::fs::read(&path)
        && existing != registration
    {
        backup_file(&path, "completions")?;
    }
    atomic_write(&path, &registration)?;
    let profile = if shell == clap_complete::Shell::Zsh {
        let zdotdir = std::env::var_os("ZDOTDIR")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .unwrap_or(home);
        let profile = zdotdir.join(".zshrc");
        update_zsh_profile(&profile, &path)?;
        Some(profile)
    } else {
        None
    };
    if let Some(profile) = profile {
        println!(
            "Installed completions at {} and registered them in {}. Open a new shell to use them.",
            path.display(),
            profile.display()
        );
    } else {
        println!(
            "Installed completions at {}. Open a new shell to use them.",
            path.display()
        );
    }
    Ok(())
}

fn dynamic_completer(
    shell: clap_complete::Shell,
) -> Option<&'static dyn clap_complete::env::EnvCompleter> {
    match shell {
        clap_complete::Shell::Bash => Some(&clap_complete::env::Bash),
        clap_complete::Shell::Elvish => Some(&clap_complete::env::Elvish),
        clap_complete::Shell::Fish => Some(&clap_complete::env::Fish),
        clap_complete::Shell::PowerShell => Some(&clap_complete::env::Powershell),
        clap_complete::Shell::Zsh => Some(&clap_complete::env::Zsh),
        _ => None,
    }
}

async fn read_stdin_prompt(timeout_seconds: Option<u64>, json: bool) -> Result<String> {
    let reading = tokio::task::spawn_blocking(|| {
        let mut input = String::new();
        stdin().read_to_string(&mut input)?;
        Ok::<_, std::io::Error>(input)
    });
    let result = if let Some(seconds) = timeout_seconds {
        match tokio::time::timeout(std::time::Duration::from_secs(seconds), reading).await {
            Ok(result) => result?,
            Err(_) => {
                let message = "timed out waiting for the prompt on standard input";
                if json {
                    let code = headless::emit_result(None, "", Some(message), None)?;
                    std::process::exit(code);
                }
                eprintln!("Timed out waiting for the prompt on standard input.");
                std::process::exit(1);
            }
        }
    } else {
        reading.await?
    };
    Ok(result?)
}

fn env_api_key() -> Option<String> {
    std::env::var(API_KEY_ENV)
        .ok()
        .filter(|key| !key.trim().is_empty())
}

fn cli_api_key(argument: Option<String>) -> Result<String> {
    if let Some(key) = argument.filter(|key| !key.trim().is_empty()) {
        eprintln!(
            "Warning: --api-key can expose the key in shell history and process listings; prefer the interactive prompt or {API_KEY_ENV}."
        );
        return Ok(key);
    }
    if let Some(key) = env_api_key() {
        return Ok(key);
    }
    if stdin().is_terminal()
        && let Ok(key) = rpassword::prompt_password("API key: ")
        && !key.trim().is_empty()
    {
        return Ok(key);
    }
    bail!("Run interactively to enter the key, or set {API_KEY_ENV} when using --method api-key")
}

fn clipboard_entries(data: &Path) -> Vec<ClipboardEntry> {
    let mut entries = clipboard::load_history(&clipboard::history_path(data));
    entries.reverse();
    entries
}

fn clipboard_preview(text: &str) -> String {
    let single_line = clipboard::single_line(text);
    const MAX_PREVIEW_CHARS: usize = 72;
    if single_line.chars().count() <= MAX_PREVIEW_CHARS {
        return single_line;
    }
    let mut preview = single_line
        .chars()
        .take(MAX_PREVIEW_CHARS.saturating_sub(1))
        .collect::<String>();
    preview.push('…');
    preview
}

fn run_clipboard(data: PathBuf, command: ClipboardCommand) -> Result<()> {
    match command {
        ClipboardCommand::Copy {
            text,
            no_system,
            no_history,
        } => {
            let text = match text {
                Some(text) => text,
                None => {
                    let mut input = Vec::new();
                    stdin()
                        .take((clipboard::MAX_HISTORY_ENTRY_BYTES + 1) as u64)
                        .read_to_end(&mut input)?;
                    if input.len() > clipboard::MAX_HISTORY_ENTRY_BYTES {
                        bail!(
                            "clipboard text exceeds {} bytes",
                            clipboard::MAX_HISTORY_ENTRY_BYTES
                        );
                    }
                    String::from_utf8(input)?
                }
            };
            if text.is_empty() {
                bail!("clipboard text cannot be empty");
            }
            let entry = if no_history {
                None
            } else {
                clipboard::record_text(&data, &text)
                    .map_err(|error| eyre!("could not update clipboard history: {error}"))?
            };
            if !no_system && let Err(error) = clipboard::copy_text(&text) {
                eprintln!("warning: system clipboard unavailable: {error}");
            }
            if no_history {
                println!("Copied to the system clipboard without recording history.");
            } else if entry.is_some() {
                println!("Copied to shared clipboard history.");
            } else {
                println!("Copied to the system clipboard.");
            }
        }
        ClipboardCommand::Paste {
            index,
            search,
            system,
        } => {
            if index == Some(0) {
                bail!("--index must be at least 1");
            }
            if search.as_deref().is_some_and(str::is_empty) {
                bail!("--search cannot be empty");
            }
            let entries = clipboard_entries(&data);
            let entry = if let Some(search) = search {
                let needle = fold_search_text(&search);
                entries
                    .iter()
                    .find(|entry| fold_search_text(&entry.text).contains(&needle))
                    .ok_or_else(|| eyre!("no clipboard history entry matches {search:?}"))
            } else {
                let index = index.unwrap_or(1);
                entries
                    .get(index - 1)
                    .ok_or_else(|| eyre!("clipboard history entry {index} does not exist"))
            }?;
            print!("{}", entry.text);
            stdout().flush()?;
            if system && let Err(error) = clipboard::copy_text(&entry.text) {
                eprintln!("warning: system clipboard unavailable: {error}");
            }
        }
        ClipboardCommand::List {
            json,
            search,
            limit,
        } => {
            if limit == Some(0) {
                bail!("--limit must be at least 1");
            }
            if search.as_deref().is_some_and(str::is_empty) {
                bail!("--search cannot be empty");
            }
            let entries = clipboard_entries(&data);
            let needle = search.as_deref().map(fold_search_text);
            let entries = entries
                .iter()
                .filter(|entry| {
                    needle.as_ref().is_none_or(|needle| {
                        fold_search_text(&entry.text).contains(needle.as_str())
                    })
                })
                .take(limit.unwrap_or(entries.len()))
                .collect::<Vec<_>>();
            let stdout = stdout();
            let mut out = std::io::BufWriter::new(stdout.lock());
            if json {
                for entry in entries {
                    serde_json::to_writer(&mut out, entry)?;
                    out.write_all(b"\n")?;
                }
            } else {
                for entry in entries {
                    writeln!(
                        out,
                        "{}\t{}\t{}",
                        entry.id,
                        entry.created_at.to_rfc3339(),
                        clipboard_preview(&entry.text)
                    )?;
                }
            }
            out.flush()?;
        }
        ClipboardCommand::Remove { index, search } => {
            if index.is_none() && search.is_none() {
                bail!("clipboard remove needs --index or --search");
            }
            if index == Some(0) {
                bail!("--index must be at least 1");
            }
            if search.as_deref().is_some_and(str::is_empty) {
                bail!("--search cannot be empty");
            }
            let removed = if let Some(search) = search {
                clipboard::remove_matching(&data, &search)
            } else {
                clipboard::remove_index(&data, index.unwrap())
            }
            .map_err(|error| eyre!("could not update clipboard history: {error}"))?;
            let Some(entry) = removed else {
                bail!("no clipboard history entry matches");
            };
            println!("Removed clipboard entry {}", entry.id);
        }
        ClipboardCommand::Export { output, force } => {
            let count = clipboard::export_history(&data, &output, force)
                .map_err(|error| eyre!("could not export clipboard history: {error}"))?;
            println!(
                "Exported {count} clipboard history entries to {}",
                output.display()
            );
        }
        ClipboardCommand::Import {
            input,
            dry_run,
            replace,
        } => {
            let (added, skipped, replaced) = if dry_run {
                clipboard::import_counts(&data, &input, replace)
            } else {
                clipboard::import_history(&data, &input, replace)
            }
            .map_err(|error| eyre!("could not import clipboard history: {error}"))?;
            let verb = if dry_run { "Would import" } else { "Imported" };
            println!(
                "{verb} {added} clipboard history entries; skipped {skipped} duplicates; replaced {replaced} entries."
            );
        }
        ClipboardCommand::Clear { keep, older_than } => {
            let count = if let Some(age) = older_than {
                let age = clipboard::parse_age(&age)
                    .map_err(|error| eyre!("invalid --older-than value: {error}"))?;
                let cutoff = Utc::now().checked_sub_signed(age).ok_or_else(|| {
                    eyre!("invalid --older-than value: age exceeds the supported date range")
                })?;
                clipboard::clear_history_before(&data, cutoff, keep.unwrap_or(usize::MAX))
                    .map_err(|error| eyre!("could not update clipboard history: {error}"))?
            } else {
                clipboard::clear_history(&data, keep.unwrap_or(0))
                    .map_err(|error| eyre!("could not update clipboard history: {error}"))?
            };
            println!("Cleared {count} clipboard history entries.");
        }
        ClipboardCommand::Send {
            destination,
            index,
            search,
            port,
            identity,
        } => {
            if index == Some(0) {
                bail!("--index must be at least 1");
            }
            let entries = clipboard_entries(&data);
            let entry = if let Some(search) = &search {
                let needle = fold_search_text(search);
                entries
                    .iter()
                    .find(|entry| fold_search_text(&entry.text).contains(&needle))
                    .ok_or_else(|| eyre!("no clipboard history entry matches {search:?}"))
            } else {
                let index = index.unwrap_or(1);
                entries
                    .get(index - 1)
                    .ok_or_else(|| eyre!("clipboard history entry {index} does not exist"))
            }?;
            clipboard::send_text_ssh(&destination, port, identity.as_deref(), &entry.text)
                .map_err(|error| eyre!("could not send clipboard text: {error}"))?;
            println!("Sent clipboard entry {} to {destination}", entry.id);
        }
        ClipboardCommand::Receive {
            destination,
            port,
            identity,
            no_system,
        } => {
            let text = clipboard::receive_text_ssh(&destination, port, identity.as_deref())
                .map_err(|error| eyre!("could not receive clipboard text: {error}"))?;
            clipboard::record_text(&data, &text)
                .map_err(|error| eyre!("could not update clipboard history: {error}"))?;
            if !no_system && let Err(error) = clipboard::copy_text(&text) {
                eprintln!("warning: system clipboard unavailable: {error}");
            }
            println!("Received clipboard text from {destination}");
        }
        ClipboardCommand::Watch {
            interval_ms,
            once,
            exclude,
            exclude_file,
        } => {
            if !(50..=60_000).contains(&interval_ms) {
                bail!("--interval-ms must be between 50 and 60000");
            }
            let mut exclusions = exclude;
            if let Some(path) = exclude_file {
                let contents = std::fs::read_to_string(&path)
                    .map_err(|error| eyre!("could not read {}: {error}", path.display()))?;
                exclusions.extend(
                    contents
                        .lines()
                        .map(str::trim)
                        .filter(|line| !line.is_empty() && !line.starts_with('#'))
                        .map(str::to_owned),
                );
            }
            exclusions.retain(|exclusion| !exclusion.trim().is_empty());
            let report = clipboard::watch_system_text(
                &data,
                Duration::from_millis(interval_ms),
                once,
                &exclusions,
                |entry| println!("Recorded clipboard entry {}", entry.id),
            )
            .map_err(|error| eyre!("could not watch the system clipboard: {error}"))?;
            if once && report.skipped > 0 {
                eprintln!("Skipped clipboard content matching an exclusion");
            }
        }
    }
    Ok(())
}

async fn run_cli_login(
    data: PathBuf,
    adopt: bool,
    target: String,
    label: Option<String>,
    method: Option<CliLoginMethod>,
    api_key: Option<String>,
    folder: Option<PathBuf>,
) -> Result<()> {
    let mut profiles = accounts::Profiles::load(data, adopt);
    let method: LoginMethod = if let Some(method) = method {
        method.into()
    } else if api_key.is_some() {
        LoginMethod::Token
    } else if folder.is_some() {
        LoginMethod::Folder
    } else if env_api_key().is_some() {
        LoginMethod::Token
    } else {
        LoginMethod::Browser
    };
    let provider = if profiles.by_slug(&target).is_some() {
        None
    } else if let Some(provider) = ProviderId::parse(&target) {
        Some(provider)
    } else {
        bail!(
            "Unknown account or provider \"{target}\". Pass a provider (claude, codex, cursor, devin) or an existing slug (e.g. codex-alt)."
        );
    };
    let key = if method == LoginMethod::Token {
        Some(cli_api_key(api_key)?)
    } else {
        None
    };
    let record = if let Some(existing) = profiles.by_slug(&target).cloned() {
        existing
    } else if let Some(provider) = provider {
        let label = label.unwrap_or_else(|| profiles.suggest_label(provider));
        let checked_folder = if method == LoginMethod::Folder {
            let path = folder
                .as_deref()
                .ok_or_else(|| eyre!("Pass --folder <path> when using --method folder"))?;
            Some(accounts::check_home(provider, path).map_err(|msg| eyre!(msg))?)
        } else {
            None
        };
        profiles.add(provider, label, checked_folder)?
    } else {
        bail!(
            "Unknown account or provider \"{target}\". Pass a provider (claude, codex, cursor, devin) or an existing slug (e.g. codex-alt)."
        );
    };
    let display = format!("{} {}", record.provider.name(), record.label);
    match method {
        LoginMethod::Folder => {
            if let Some(path) = folder {
                let checked = accounts::check_home(record.provider, &path)
                    .map_err(|message| eyre!(message))?;
                profiles.set_home(record.id, checked)?;
            }
            println!("Linked {display}.");
        }
        LoginMethod::Token => {
            let key = key.ok_or_else(|| eyre!("Missing API key"))?;
            accounts::save_token(&profiles, record.id, &key)
                .await
                .map_err(|message| eyre!(message))?;
            println!("Saved credentials for {display}.");
        }
        LoginMethod::Acp => {
            println!("Complete ACP sign-in for {display} in your browser.");
            accounts::acp_sign_in(&profiles, record.id)
                .await
                .map_err(|message| eyre!(message))?;
            println!("Connected {display}.");
        }
        LoginMethod::Browser if record.provider == ProviderId::Claude => {
            run_claude_cli_login(&profiles, &record, false)?;
            println!("Connected {display}.");
        }
        LoginMethod::Terminal if record.provider == ProviderId::Claude => {
            run_claude_cli_login(&profiles, &record, true)?;
            println!("Connected {display}.");
        }
        LoginMethod::Browser if record.provider == ProviderId::Cursor => {
            run_cursor_cli_login(false)?;
            println!("Connected {display}.");
        }
        LoginMethod::Terminal if record.provider == ProviderId::Cursor => {
            run_cursor_cli_login(true)?;
            println!("Connected {display}.");
        }
        LoginMethod::Browser => {
            println!("Complete sign-in for {display} in your browser.");
            let link: accounts::Link = Box::new(|url| {
                println!(
                    "If the browser did not open, or opened the wrong account, use this link:\n{url}\n"
                );
            });
            accounts::sign_in(&profiles, record.id, link)
                .await
                .map_err(|message| eyre!(message))?;
            println!("Connected {display}. Open Hyperlattice or refresh usage with R.");
        }
        LoginMethod::Terminal => {
            bail!("Run Hyperlattice and choose \"Sign in with the official CLI\" for {display}.");
        }
    }
    Ok(())
}

fn run_claude_cli_login(
    profiles: &accounts::Profiles,
    record: &accounts::AccountRecord,
    interactive: bool,
) -> Result<()> {
    let dir = profiles
        .target_directory(record.id)
        .ok_or_else(|| eyre!("Could not resolve Claude profile directory"))?;
    std::fs::create_dir_all(&dir)?;
    let mut command = std::process::Command::new("claude");
    command.args(["auth", "login"]);
    if !interactive {
        command.arg("--claudeai");
    }
    if !profiles.adopted(record.id) {
        command
            .env("CLAUDE_CONFIG_DIR", &dir)
            .env_remove("ANTHROPIC_API_KEY");
    }
    let status = command.status()?;
    if !status.success() {
        bail!("Claude sign-in did not finish");
    }
    Ok(())
}

fn run_cursor_cli_login(no_open_browser: bool) -> Result<()> {
    let search_path = hl_engine::process::path_with_user_bins();
    let dirs: Vec<PathBuf> = search_path
        .as_ref()
        .cloned()
        .or_else(|| std::env::var_os("PATH"))
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    let mut last_not_found = None;
    for program in ProviderId::Cursor.cli_binaries() {
        let mut candidates = Vec::new();
        if cfg!(windows) {
            for dir in &dirs {
                for ext in ["exe", "cmd", "bat"] {
                    let path = dir.join(format!("{program}.{ext}"));
                    if path.is_file() {
                        candidates.push(path);
                        break;
                    }
                }
            }
        }
        candidates.push(PathBuf::from(program));
        for candidate in candidates {
            let mut command = std::process::Command::new(&candidate);
            command.arg("login");
            if let Some(path) = &search_path {
                command.env("PATH", path);
            }
            if no_open_browser {
                command.env("NO_OPEN_BROWSER", "1");
            }
            match command.status() {
                Ok(status) => {
                    if !status.success() {
                        bail!("Cursor sign-in did not finish");
                    }
                    return Ok(());
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    last_not_found = Some(error);
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
    if let Some(error) = last_not_found {
        return Err(error.into());
    }
    bail!("Cursor CLI not found")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_watch_exit_keys_are_explicit() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

        for (code, modifiers) in [
            (KeyCode::Esc, KeyModifiers::NONE),
            (KeyCode::Char('q'), KeyModifiers::NONE),
            (KeyCode::Char('Q'), KeyModifiers::SHIFT),
            (KeyCode::Char('c'), KeyModifiers::CONTROL),
        ] {
            assert!(node_watch_exit_event(&Event::Key(KeyEvent::new(
                code, modifiers
            ))));
        }
        for (code, modifiers) in [
            (KeyCode::Char('x'), KeyModifiers::NONE),
            (KeyCode::Char('q'), KeyModifiers::CONTROL),
            (KeyCode::Char('c'), KeyModifiers::NONE),
        ] {
            assert!(!node_watch_exit_event(&Event::Key(KeyEvent::new(
                code, modifiers
            ))));
        }
    }

    #[test]
    fn node_watch_frame_clears_every_rewritten_line() {
        assert_eq!(
            node_watch_frame("short\n", false, (80, 24)),
            "\x1b[H\x1b[2Kshort\x1b[J"
        );
        assert_eq!(
            node_watch_frame("one\ntwo\n", false, (80, 24)),
            "\x1b[H\x1b[2Kone\r\n\x1b[2Ktwo\x1b[J"
        );
        assert!(
            node_watch_frame("short\n", true, (80, 24)).starts_with("\x1b[2J\x1b[H\x1b[2Kshort")
        );
    }

    #[test]
    fn node_watch_frame_stays_inside_terminal_width_and_height() {
        assert_eq!(
            node_watch_frame("abcdef\na界bc\n", false, (4, 24)),
            "\x1b[H\x1b[2Kabcd\r\n\x1b[2Ka界b\x1b[J"
        );
        assert_eq!(
            node_watch_frame("one\ntwo\nthree\n", false, (80, 2)),
            "\x1b[H\x1b[2Kone\r\n\x1b[2Ktwo\x1b[J"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn project_selectors_accept_legacy_unicode_ids() {
        let root = PathBuf::from("/tmp/e\u{301}");
        let project = hl_core::Project {
            id: history::project_id(&root),
            root: root.clone(),
            name: "project".into(),
        };
        assert!(project_id_matches(
            &project,
            &history::legacy_project_id(&root).to_string()
        ));
        assert!(project_id_matches(&project, &project.id.to_string()));
    }

    #[test]
    fn transcript_search_normalizes_unicode_case_on_both_sides() {
        let event = hl_core::AgentEvent::UserMessage("une école publique".into());
        assert!(hl_core::event_matches_search(&event, "ÉCOLE"));
        assert!(hl_core::event_matches_search(&event, "ecole"));
    }

    #[test]
    fn broken_pipe_errors_are_detected_for_quiet_pipe_exits() {
        let error: eyre::Report =
            std::io::Error::new(std::io::ErrorKind::BrokenPipe, "closed").into();
        assert!(is_broken_pipe(&error));
        let other: eyre::Report =
            std::io::Error::new(std::io::ErrorKind::NotFound, "missing").into();
        assert!(!is_broken_pipe(&other));
    }

    #[test]
    fn transcript_snippets_replace_terminal_controls() {
        let event = hl_core::AgentEvent::UserMessage("before \x1b[2J retry after".into());
        let snippet = transcript_snippet(&[event], "retry").unwrap();
        assert!(!snippet.chars().any(char::is_control));
        assert!(snippet.contains('\u{fffd}'));
    }

    #[test]
    fn transcript_snippets_preserve_case_and_match_unicode_case() {
        assert_eq!(
            snippet_at("open src/RequestHandler.rs now", "requesthandler").as_deref(),
            Some("open src/RequestHandler.rs now")
        );
        assert_eq!(
            snippet_at("aller au CAFÉ maintenant", "café").as_deref(),
            Some("aller au CAFÉ maintenant")
        );
        assert_eq!(
            snippet_at("aller au CAFÉ maintenant", "cafe").as_deref(),
            Some("aller au CAFÉ maintenant")
        );
        assert_eq!(
            snippet_at("status ΟΣ complete", "ος").as_deref(),
            Some("status ΟΣ complete")
        );
        assert_eq!(
            snippet_at("aller au CAFÉ maintenant", "cafe").as_deref(),
            Some("aller au CAFÉ maintenant")
        );
        assert_eq!(
            snippet_at("ouvrir l’atelier", "l'atelier").as_deref(),
            Some("ouvrir l’atelier")
        );
    }

    #[test]
    fn invalid_since_values_return_errors_instead_of_panicking() {
        for value in ["1日", "9223372036854775807d", "100000000d"] {
            assert!(parse_since(value).is_err(), "{value} should be invalid");
        }
        assert!(parse_since("24h").is_ok());
    }

    #[test]
    fn copied_path_flags_track_config_and_data_overrides_independently() {
        assert_eq!(
            copied_path_flags(true, false, false, false, false, false),
            (true, false)
        );
        assert_eq!(
            copied_path_flags(false, true, false, false, false, false),
            (false, true)
        );
        assert_eq!(
            copied_path_flags(false, false, true, false, false, false),
            (true, true)
        );
        assert_eq!(
            copied_path_flags(false, false, false, true, false, false),
            (true, false)
        );
        assert_eq!(
            copied_path_flags(false, false, false, false, true, false),
            (false, true)
        );
        assert_eq!(
            copied_path_flags(false, false, false, false, false, true),
            (true, true)
        );
    }

    #[test]
    fn copied_paths_are_absolute_before_being_written_to_the_clipboard() {
        let relative = PathBuf::from("state");
        assert_eq!(
            absolute_cli_path(&relative),
            std::env::current_dir().unwrap().join("state")
        );
        let absolute = PathBuf::from("/tmp/hyperlattice-state");
        assert_eq!(absolute_cli_path(&absolute), absolute);
    }

    #[test]
    fn copied_remote_commands_only_warn_for_unrecoverable_explicit_tokens() {
        assert!(engine_token_unavailable(
            "tcp://builder.example:7331",
            Some("token"),
            None,
            None
        ));
        assert!(!engine_token_unavailable(
            "tcp://builder.example:7331",
            Some("token"),
            Some("token"),
            None
        ));
        assert!(!engine_token_unavailable(
            "tcp://builder.example:7331",
            Some("token"),
            None,
            Some("token")
        ));
        assert!(!engine_token_unavailable(
            "ssh://builder.example",
            Some("token"),
            None,
            None
        ));
        assert!(!engine_token_unavailable(
            "tcp://builder.example:7331",
            None,
            None,
            None
        ));
    }
}

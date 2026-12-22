//! `hyperlattice`: the per-machine command line for the Hyperlattice coordination layer.
//!
//! What remains after the December 2026 pivot is the machine layer: saved machines, mux
//! nodes, terminal panes, handoff packages, and the shared context store. The loop daemon
//! described in docs/implementation-plan.md builds on these.

use clap::{Args as ClapArgs, CommandFactory, Parser, Subcommand};
use eyre::{Result, bail};
use hyperlattice::context_cli::ContextCommand;
use hyperlattice::daemon_cli::{self, DaemonCommand, ThreadsArgs, WatchArgs};
use hyperlattice::fork_cli::{self, ForkArgs};
use hyperlattice::handoff_cli::HandoffCommand;
use hyperlattice::hooks_cli::{self, HooksCommand};
use hyperlattice::hosts;
use hyperlattice::hub_cli::{self, HubCommand};
use hyperlattice::loop_cli::{self, LoopCommand};
use hyperlattice::paths::Paths;
use hyperlattice::peer_cli::{self, PeerCommand};
use std::ffi::OsString;
use std::io::{IsTerminal, Write, stdin, stdout};
use std::path::PathBuf;
use tokio::time::Duration;

#[derive(Debug, Parser)]
#[command(
    name = "hyperlattice",
    version,
    about = "Coordination layer for coding agents across tools and machines"
)]
struct Args {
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
        global = true,
        value_name = "LABEL_OR_NAME",
        help = "Run a `mux` API command on a saved machine from `hyperlattice machine list`"
    )]
    machine: Option<String>,
    #[command(subcommand)]
    command: CliCommand,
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
    #[command(about = "Run the background process that follows agent threads")]
    Daemon {
        #[command(subcommand)]
        command: DaemonCommand,
    },
    #[command(about = "List agent threads on this machine")]
    Threads(ThreadsArgs),
    #[command(about = "Print a thread's file changes as they happen")]
    Watch(WatchArgs),
    #[command(about = "Pair with other machines")]
    Peer {
        #[command(subcommand)]
        command: PeerCommand,
    },
    #[command(about = "Work in a loop with other people's agents")]
    Loop {
        #[command(subcommand)]
        command: LoopCommand,
    },
    #[command(about = "Continue someone else's thread in your own tool")]
    Fork(ForkArgs),
    #[command(about = "Install or remove the hooks that warn agents before they collide")]
    Hooks {
        #[command(subcommand)]
        command: HooksCommand,
    },
    #[command(about = "Join an organization's hub, or serve one")]
    Hub {
        #[command(subcommand)]
        command: HubCommand,
    },
    #[command(about = "Serve the loop tools to an agent over standard input and output")]
    Mcp,
    #[command(
        about = "Use the app from a terminal: threads, projects, workflows and more",
        disable_help_flag = true
    )]
    App {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        arguments: Vec<OsString>,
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
    #[command(about = "Probe the local and named remote mux nodes")]
    Nodes {
        #[command(subcommand)]
        command: Option<hosts::NodesCommand>,
        #[command(flatten)]
        probe: NodeProbeArgs,
    },
    #[command(about = "Create, transfer, inspect, and restore session handoff packages")]
    Handoff {
        #[command(subcommand)]
        command: HandoffCommand,
    },
    #[command(about = "Read and write the shared context store")]
    Context {
        #[command(subcommand)]
        command: ContextCommand,
    },
    #[command(about = "Print shell completions", visible_alias = "completions")]
    Completion {
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
}

fn main() -> Result<()> {
    clap_complete::CompleteEnv::with_factory(Args::command).complete();
    let args = Args::parse();
    if args.machine.is_some() && !matches!(&args.command, CliCommand::Mux { .. }) {
        bail!("--machine only applies to `hyperlattice mux` commands that talk to a mux server");
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    match runtime.block_on(run_cli(args)) {
        Err(error) if is_broken_pipe(&error) => std::process::exit(0),
        result => result,
    }
}

async fn run_cli(args: Args) -> Result<()> {
    let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
    match args.command {
        CliCommand::Mux {
            command,
            mut connection,
        } => {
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
            hl_mux::cli::run_mux(paths.data.join("mux"), command, connection).await
        }
        CliCommand::Daemon { command } => daemon_cli::run(&paths, command).await,
        CliCommand::Threads(args) => daemon_cli::threads(&paths, args).await,
        CliCommand::Watch(args) => daemon_cli::watch(&paths, args).await,
        CliCommand::Peer { command } => peer_cli::run(&paths, command).await,
        CliCommand::Loop { command } => loop_cli::run(&paths, command).await,
        CliCommand::Fork(args) => fork_cli::run(&paths, args).await,
        CliCommand::Hooks { command } => hooks_cli::run(&paths, command).await,
        CliCommand::Hub { command } => hub_cli::run(&paths, command).await,
        CliCommand::Mcp => Ok(hl_mcp::serve(&daemon_cli::home(&paths)).await?),
        CliCommand::App { arguments } => daemon_cli::app(&paths, &arguments).await,
        CliCommand::Hosts { command } => hosts::run(&paths, command).await,
        CliCommand::Machine { command } => hyperlattice::machine::run(&paths, command).await,
        CliCommand::Nodes { command, probe } => run_nodes(paths, command, probe).await,
        CliCommand::Handoff { command } => hyperlattice::handoff_cli::run(&paths, command),
        CliCommand::Context { command } => hyperlattice::context_cli::run(paths.data, command),
        CliCommand::Completion { shell } => {
            let Some(completer) = dynamic_completer(shell) else {
                bail!("unsupported completion shell");
            };
            completer.write_registration(
                "COMPLETE",
                "hyperlattice",
                "hyperlattice",
                "hyperlattice",
                &mut stdout(),
            )?;
            Ok(())
        }
    }
}

async fn run_nodes(
    paths: Paths,
    command: Option<hosts::NodesCommand>,
    probe: NodeProbeArgs,
) -> Result<()> {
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
            let refresh =
                hosts::refresh_nodes_cache(&paths, timeout, probe.jobs, !probe.no_autostart);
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
    Ok(())
}

fn is_broken_pipe(error: &eyre::Report) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::BrokenPipe)
    })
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

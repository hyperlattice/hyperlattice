use chrono::{DateTime, Utc};
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use eyre::{Result, bail, eyre};
use hl_core::{
    AccountId, EngineCommand, EngineEvent, LoginMethod, ProviderId, SessionId, SessionMeta,
    UsageState,
};
use hl_engine::accounts;
use hl_engine::fake::{self, FakeOptions};
use hl_engine::live::{self, LiveOptions};
use hyperlattice::headless::{self, Permission as ExecPermission};
use hyperlattice::paths::{Launch, Paths, launch_dir};
use hyperlattice::remote;
use hyperlattice::remote_vm;
use hyperlattice::settings_transfer;
use hyperlattice::setup;
use hyperlattice::{export, runtime};
use rayon::prelude::*;
use sha2::{Digest, Sha256};
use std::io::{IsTerminal, Read, Write, stdin, stdout};
use std::path::{Path, PathBuf};
use tokio::time::{Duration, Instant, timeout};

const API_KEY_ENV: &str = "HYPERLATTICE_API_KEY";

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
    #[command(subcommand)]
    command: Option<CliCommand>,
}

#[derive(Debug, Subcommand)]
enum CliCommand {
    #[command(about = "Manage persistent terminal multiplexor sessions")]
    Mux {
        #[command(subcommand)]
        command: hl_mux::cli::MuxCommand,
    },
    #[command(about = "Print shell completions", visible_alias = "completions")]
    Completion {
        #[arg(value_enum)]
        shell: clap_complete::Shell,
        #[arg(long, help = "Install completions for bash, fish, or zsh")]
        install: bool,
    },
    #[command(
        about = "Sync and run workspaces on SSH cloud machines",
        visible_alias = "cloud"
    )]
    Remote {
        #[command(subcommand)]
        command: RemoteCommand,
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
    #[command(about = "List imported projects and session counts")]
    Projects {
        #[arg(long, help = "Print newline-delimited JSON")]
        json: bool,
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
    #[command(about = "Run one prompt without the interactive UI")]
    Exec {
        prompt: String,
        #[arg(long, help = "Continue an existing session instead of creating one")]
        session: Option<String>,
        #[arg(
            long,
            conflicts_with = "session",
            help = "Continue the most recent session"
        )]
        last: bool,
        #[arg(long, help = "Fork an existing session instead of creating one")]
        fork: Option<String>,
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
        #[arg(long, value_enum, default_value_t = ExecPermission::Auto)]
        permission: ExecPermission,
        #[arg(long)]
        timeout: Option<u64>,
        #[arg(long)]
        output_last_message: Option<PathBuf>,
        #[arg(long, help = "Print newline-delimited JSON events")]
        json: bool,
        #[arg(long, help = "Attach an image to the prompt")]
        image: Vec<PathBuf>,
        #[arg(long, help = "Attach a file to the prompt")]
        file: Vec<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum RemoteCommand {
    #[command(about = "Add or replace an SSH workspace")]
    Add {
        name: String,
        host: String,
        #[arg(long)]
        user: Option<String>,
        #[arg(long)]
        port: Option<u16>,
        #[arg(long, default_value = "hyperlattice-workspace")]
        path: String,
        #[arg(long)]
        identity: Option<PathBuf>,
        #[arg(long, help = "SSH jump host such as user@bastion")]
        jump: Option<String>,
        #[arg(long, help = "Send an SSH keepalive every N seconds")]
        keepalive: Option<u16>,
        #[arg(long, help = "Reuse SSH connections for this many seconds")]
        control_persist: Option<u16>,
        #[arg(long, help = "Forward the local SSH agent to this trusted workspace")]
        forward_agent: bool,
        #[arg(long)]
        force: bool,
    },
    #[command(about = "List configured SSH workspaces")]
    List {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Remove an SSH workspace")]
    Remove { name: String },
    #[command(about = "Sync the local folder to an SSH workspace")]
    Sync {
        name: String,
        #[arg(long, default_value = ".")]
        local: PathBuf,
        #[arg(long, help = "Delete remote files missing locally")]
        delete: bool,
        #[arg(long, help = "Additional rsync exclude pattern")]
        exclude: Vec<String>,
        #[arg(long, help = "Show what rsync would transfer without writing files")]
        dry_run: bool,
        #[arg(long, help = "Sync the remote workspace back into the local folder")]
        download: bool,
        #[arg(long, value_name = "KBPS", help = "Cap rsync transfer rate in KiB/s")]
        bwlimit: Option<u64>,
        #[arg(
            long,
            help = "Compare file checksums instead of only size and timestamp"
        )]
        checksum: bool,
        #[arg(long, help = "Keep partially transferred files for resumable syncs")]
        partial: bool,
        #[arg(long, help = "Print rsync transfer statistics")]
        stats: bool,
    },
    #[command(about = "Copy a local file or folder into an SSH workspace")]
    Push {
        name: String,
        local: PathBuf,
        #[arg(help = "Destination path relative to the workspace")]
        remote: String,
    },
    #[command(about = "Copy a file or folder out of an SSH workspace")]
    Pull {
        name: String,
        #[arg(help = "Source path relative to the workspace")]
        remote: String,
        local: PathBuf,
    },
    #[command(about = "Forward ports through an SSH workspace")]
    Tunnel {
        name: String,
        #[arg(long, help = "Local forwarding rule such as 3000:localhost:3000")]
        local: Vec<String>,
        #[arg(long, help = "Reverse forwarding rule such as 8080:localhost:3000")]
        remote: Vec<String>,
    },
    #[command(about = "Install this Hyperlattice executable in an SSH workspace")]
    Bootstrap {
        name: String,
        #[arg(long, help = "Run a local setup script on the remote after installing")]
        script: Option<PathBuf>,
    },
    #[command(about = "Download a compressed snapshot of an SSH workspace")]
    Snapshot {
        name: String,
        output: PathBuf,
        #[arg(long, help = "Replace an existing snapshot file")]
        force: bool,
        #[arg(long, help = "Exclude a tar pattern from the snapshot")]
        exclude: Vec<String>,
    },
    #[command(about = "Restore a compressed snapshot into an SSH workspace")]
    Restore { name: String, input: PathBuf },
    #[command(about = "Open an interactive shell in an SSH workspace")]
    Shell { name: String },
    #[command(about = "Check local and remote SSH workspace requirements")]
    Doctor {
        name: String,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Run a Hyperlattice agent prompt in an SSH workspace")]
    Agent {
        name: String,
        prompt: String,
        #[arg(long, default_value = ".")]
        local: PathBuf,
        #[arg(long, help = "Sync before running")]
        sync: bool,
        #[arg(long, help = "Delete remote files missing locally when syncing")]
        delete: bool,
        #[arg(long, help = "Additional rsync exclude pattern when syncing")]
        exclude: Vec<String>,
        #[arg(long, help = "Sync the remote workspace back after running")]
        download: bool,
        #[arg(long, help = "Set a remote environment variable as NAME=value")]
        env: Vec<String>,
        #[arg(
            long = "env-file",
            help = "Read remote environment variables from a KEY=VALUE file"
        )]
        env_file: Vec<PathBuf>,
        #[arg(long, help = "Maximum remote command runtime in seconds")]
        timeout: Option<u64>,
        #[arg(last = true, help = "Additional hyperlattice exec arguments")]
        exec_args: Vec<String>,
    },
    #[command(about = "Run a command across comma-separated SSH workspaces")]
    RunAll {
        #[arg(help = "Comma-separated workspace names")]
        names: String,
        #[arg(long, help = "Set a remote environment variable as NAME=value")]
        env: Vec<String>,
        #[arg(
            long = "env-file",
            help = "Read remote environment variables from a KEY=VALUE file"
        )]
        env_file: Vec<PathBuf>,
        #[arg(long, help = "Maximum remote command runtime in seconds")]
        timeout: Option<u64>,
        #[arg(long, help = "Stop after the first failing workspace")]
        stop_on_error: bool,
        #[arg(long, default_value_t = 1, help = "Workspaces to run at once (1-8)")]
        jobs: usize,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    #[command(about = "Run a command in an SSH workspace")]
    Run {
        name: String,
        #[arg(long, default_value = ".")]
        local: PathBuf,
        #[arg(long, help = "Sync before running")]
        sync: bool,
        #[arg(long, help = "Delete remote files missing locally when syncing")]
        delete: bool,
        #[arg(long, help = "Additional rsync exclude pattern when syncing")]
        exclude: Vec<String>,
        #[arg(long, help = "Sync the remote workspace back after running")]
        download: bool,
        #[arg(long, help = "Set a remote environment variable as NAME=value")]
        env: Vec<String>,
        #[arg(
            long = "env-file",
            help = "Read remote environment variables from a KEY=VALUE file"
        )]
        env_file: Vec<PathBuf>,
        #[arg(long, help = "Maximum remote command runtime in seconds")]
        timeout: Option<u64>,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    #[command(about = "Provision and manage Multipass cloud VMs")]
    Vm {
        #[command(subcommand)]
        command: Box<RemoteVmCommand>,
    },
}

#[derive(Debug, Subcommand)]
enum RemoteVmCommand {
    #[command(about = "Write an example cloud VM TOML spec")]
    InitSpec {
        path: PathBuf,
        #[arg(long, help = "Replace an existing spec file")]
        force: bool,
    },
    #[command(about = "Create a Multipass VM and register it as a cloud workspace")]
    Create {
        name: String,
        #[arg(long, help = "Multipass image name or alias")]
        image: Option<String>,
        #[arg(long, help = "Read VM defaults from a TOML spec file")]
        spec: Option<PathBuf>,
        #[arg(
            long,
            help = "Print the resolved VM plan as JSON without creating anything"
        )]
        dry_run: bool,
        #[arg(long, help = "Number of virtual CPUs")]
        cpus: Option<u16>,
        #[arg(long, help = "VM memory size such as 2G")]
        memory: Option<String>,
        #[arg(long, help = "VM disk size such as 10G")]
        disk: Option<String>,
        #[arg(long, help = "SSH private key to authorize in the VM")]
        identity: Option<PathBuf>,
        #[arg(long)]
        path: Option<String>,
        #[arg(long, help = "Replace an existing workspace registration")]
        force: bool,
        #[arg(long, help = "Adopt and start an existing Multipass VM")]
        reuse: bool,
        #[arg(long, help = "Seconds to wait for SSH readiness")]
        timeout: Option<u64>,
        #[arg(long, help = "Number of VMs to create")]
        count: Option<u8>,
        #[arg(long, help = "Maximum number of VMs to provision at once")]
        jobs: Option<u8>,
        #[arg(long, help = "Install Hyperlattice in each VM after registration")]
        bootstrap: bool,
        #[arg(long, help = "Run a local setup script after bootstrapping each VM")]
        script: Option<PathBuf>,
        #[arg(long, help = "Forward the local SSH agent to these trusted VMs")]
        forward_agent: bool,
        #[arg(long, help = "Install an apt package through cloud-init")]
        package: Vec<String>,
        #[arg(long, help = "Add a Multipass network specification")]
        network: Vec<String>,
        #[arg(long, help = "Attach the VM to the host network bridge")]
        bridged: bool,
    },

    #[command(about = "Run a command in a disposable Multipass VM")]
    Run {
        #[arg(
            long,
            help = "VM/workspace base name (a unique suffix is always added)"
        )]
        name: Option<String>,
        #[arg(long, help = "Multipass image name or alias")]
        image: Option<String>,
        #[arg(long, help = "Read VM defaults from a TOML spec file")]
        spec: Option<PathBuf>,
        #[arg(long, help = "Number of virtual CPUs")]
        cpus: Option<u16>,
        #[arg(long, help = "VM memory size such as 2G")]
        memory: Option<String>,
        #[arg(long, help = "VM disk size such as 10G")]
        disk: Option<String>,
        #[arg(long, help = "SSH private key to authorize in the VM")]
        identity: Option<PathBuf>,
        #[arg(long)]
        path: Option<String>,
        #[arg(long, help = "Seconds to wait for VM SSH readiness")]
        create_timeout: Option<u64>,
        #[arg(long, help = "Number of disposable VMs to run across")]
        count: Option<u8>,
        #[arg(long, help = "Maximum number of VMs to provision or use at once")]
        jobs: Option<u8>,
        #[arg(long, help = "Install Hyperlattice in the VM before running")]
        bootstrap: bool,
        #[arg(long, help = "Run a local setup script after bootstrapping")]
        script: Option<PathBuf>,
        #[arg(long, help = "Forward the local SSH agent to this trusted VM")]
        forward_agent: bool,
        #[arg(long, help = "Install an apt package through cloud-init")]
        package: Vec<String>,
        #[arg(long, help = "Add a Multipass network specification")]
        network: Vec<String>,
        #[arg(long, help = "Attach the VM to the host network bridge")]
        bridged: bool,
        #[arg(long, default_value = ".")]
        local: PathBuf,
        #[arg(long, help = "Sync the local folder before running")]
        sync: bool,
        #[arg(long, help = "Delete remote files missing locally when syncing")]
        delete: bool,
        #[arg(long, help = "Additional rsync exclude pattern when syncing")]
        exclude: Vec<String>,
        #[arg(long, help = "Sync the remote workspace back after running")]
        download: bool,
        #[arg(long, help = "Set a remote environment variable as NAME=value")]
        env: Vec<String>,
        #[arg(
            long = "env-file",
            help = "Read remote environment variables from a KEY=VALUE file"
        )]
        env_file: Vec<PathBuf>,
        #[arg(long, help = "Maximum remote command runtime in seconds")]
        timeout: Option<u64>,
        #[arg(
            long,
            help = "Run a Hyperlattice agent prompt; trailing arguments become exec options"
        )]
        agent: Option<String>,
        #[arg(long, help = "Purge deleted Multipass VMs after cleanup")]
        purge: bool,
        #[arg(last = true)]
        command: Vec<String>,
    },
    #[command(about = "Clone a stopped registered VM into a new cloud workspace")]
    Clone {
        source: String,
        name: String,
        #[arg(long, help = "Replace an existing workspace registration")]
        force: bool,
        #[arg(long, default_value_t = 90, help = "Seconds to wait for SSH readiness")]
        timeout: u64,
    },
    #[command(about = "Take a Multipass VM snapshot while the VM is stopped")]
    Snapshot {
        name: String,
        #[arg(long, help = "Snapshot name using Multipass instance-name rules")]
        snapshot: Option<String>,
        #[arg(long)]
        comment: Option<String>,
    },
    #[command(about = "Restore a Multipass VM snapshot")]
    Restore {
        name: String,
        snapshot: String,
        #[arg(long, help = "Confirm discarding the current VM state")]
        destructive: bool,
    },
    #[command(about = "Delete a Multipass VM and remove its workspace registration")]
    Delete {
        name: String,
        #[arg(long, help = "Permanently purge the deleted VM")]
        purge: bool,
    },
    #[command(about = "Start one or more Multipass VMs")]
    Start { names: Vec<String> },
    #[command(about = "Stop one or more Multipass VMs")]
    Stop { names: Vec<String> },
    #[command(about = "Restart one or more Multipass VMs")]
    Restart { names: Vec<String> },
    #[command(about = "Suspend one or more Multipass VMs without stopping their workloads")]
    Suspend { names: Vec<String> },
    #[command(about = "Wait for Multipass VMs to become reachable over SSH")]
    Wait {
        names: Vec<String>,
        #[arg(long, default_value_t = 90, help = "Seconds to wait for SSH readiness")]
        timeout: u64,
        #[arg(long, help = "Only wait for SSH, not first-boot cloud-init completion")]
        skip_cloud_init: bool,
        #[arg(
            long,
            default_value_t = 4,
            help = "Maximum number of VMs to wait for at once"
        )]
        jobs: u8,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Mount a host directory inside a Multipass VM")]
    Mount {
        name: String,
        source: PathBuf,
        target: Option<PathBuf>,
    },
    #[command(about = "Unmount a host directory from a Multipass VM")]
    Unmount { name: String, target: PathBuf },
    #[command(about = "Copy files between the host and Multipass VMs")]
    Copy { source: String, destination: String },
    #[command(about = "List available Multipass VM images")]
    Images {
        filter: Option<String>,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "List Multipass networks available to VMs")]
    Networks {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "List Multipass VMs and cloud workspace registration")]
    List {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Show Multipass VM state and addresses")]
    Status {
        name: String,
        #[arg(long)]
        json: bool,
    },
}

fn main() -> Result<()> {
    clap_complete::CompleteEnv::with_factory(Args::command).complete();
    let args = Args::parse();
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

fn is_broken_pipe(error: &eyre::Report) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::BrokenPipe)
    })
}

fn load_remote_env(files: &[PathBuf], cli_env: Vec<String>) -> Result<Vec<String>> {
    let mut env = Vec::new();
    for path in files {
        env.extend(remote::load_env_file(path)?);
    }
    env.extend(cli_env);
    let mut merged = std::collections::BTreeMap::new();
    for value in env {
        let name = value
            .split_once('=')
            .map_or(value.as_str(), |(name, _)| name);
        merged.insert(name.to_owned(), value);
    }
    Ok(merged.into_values().collect())
}

async fn run_cli(args: Args) -> Result<()> {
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
    let live_engine = matches!(args.engine, EngineKind::Live);
    match args.command {
        Some(CliCommand::Mux { command }) => {
            let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
            return hl_mux::cli::run_mux(paths.data.join("mux"), command).await;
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
        Some(CliCommand::Remote { command }) => {
            let preview = matches!(
                &command,
                RemoteCommand::Vm { command }
                    if matches!(
                        command.as_ref(),
                        RemoteVmCommand::Create { dry_run: true, .. }
                    )
            );
            let paths = if preview {
                Paths::select(args.config_dir, args.data_dir, args.home)?
            } else {
                Paths::resolve(args.config_dir, args.data_dir, args.home)?
            };
            match command {
                RemoteCommand::Vm { command } => {
                    match *command {
                        RemoteVmCommand::InitSpec { path, force } => {
                            remote_vm::write_spec(&path, force)?;
                            println!("Wrote VM spec {}", path.display());
                        }
                        RemoteVmCommand::Run {
                            name,
                            image,
                            spec,
                            cpus,
                            memory,
                            disk,
                            identity,
                            path,
                            create_timeout,
                            count,
                            jobs,
                            bootstrap,
                            script,
                            forward_agent,
                            package,
                            network,
                            bridged,
                            local,
                            sync,
                            delete,
                            exclude,
                            download,
                            env,
                            env_file,
                            timeout,
                            agent,
                            purge,
                            command,
                        } => {
                            if timeout == Some(0) {
                                bail!("--timeout must be at least 1 second");
                            }
                            if agent.is_none() && command.is_empty() {
                                bail!("remote vm run needs a command after --");
                            }
                            let spec = spec
                                .as_deref()
                                .map(remote_vm::load_spec)
                                .transpose()?
                                .unwrap_or_default();
                            let mut packages = spec.packages;
                            packages.extend(package);
                            if agent.is_some() {
                                for required in ["curl", "npm"] {
                                    if !packages.iter().any(|item| item == required) {
                                        packages.push(required.into());
                                    }
                                }
                            }
                            let mut networks = spec.networks;
                            networks.extend(network);
                            let id = uuid::Uuid::new_v4().simple().to_string();
                            let base = name.unwrap_or_else(|| "hl-job".into());
                            let name = format!("{base}-{}", &id[..12]);
                            let options = remote_vm::CreateOptions {
                                name,
                                image: image.or(spec.image).unwrap_or_else(|| "lts".into()),
                                cpus: cpus.or(spec.cpus),
                                memory: memory.or(spec.memory),
                                disk: disk.or(spec.disk),
                                identity: identity.or(spec.identity),
                                workspace_path: path
                                    .or(spec.workspace_path)
                                    .unwrap_or_else(|| "hyperlattice-workspace".into()),
                                bootstrap: bootstrap
                                    || spec.bootstrap.unwrap_or(false)
                                    || agent.is_some(),
                                bootstrap_script: script.or(spec.bootstrap_script),
                                forward_agent: remote_vm::resolve_forward_agent(
                                    forward_agent,
                                    spec.forward_agent,
                                )?,
                                packages,
                                networks,
                                bridged: bridged || spec.bridged.unwrap_or(false),
                                force: false,
                                reuse: false,
                                timeout_seconds: create_timeout
                                    .or(spec.timeout_seconds)
                                    .unwrap_or(90),
                            };
                            let count = count.or(spec.count).unwrap_or(1);
                            let jobs = jobs.or(spec.jobs).unwrap_or(4);
                            if count == 0 {
                                bail!("--count must be at least 1");
                            }
                            if jobs == 0 {
                                bail!("--jobs must be at least 1");
                            }
                            if count > 1 && download {
                                bail!(
                                    "--download is not supported when running across multiple VMs"
                                );
                            }
                            let env = load_remote_env(&env_file, env)?;
                            let run_options = remote::RunOptions {
                                local: Some(&local),
                                sync_first: sync,
                                download_back: download,
                                delete,
                                excludes: &exclude,
                                env: &env,
                                timeout_seconds: timeout,
                            };
                            let code = if count > 1 {
                                if let Some(prompt) = agent.as_deref() {
                                    remote_vm::agent_ephemeral_fleet(
                                        &paths.config,
                                        &options,
                                        remote_vm::EphemeralFleetConfig { count, jobs, purge },
                                        run_options,
                                        prompt,
                                        &command,
                                    )?
                                } else {
                                    remote_vm::run_ephemeral_fleet(
                                        &paths.config,
                                        &options,
                                        remote_vm::EphemeralFleetConfig { count, jobs, purge },
                                        run_options,
                                        &command,
                                    )?
                                }
                            } else if let Some(prompt) = agent.as_deref() {
                                remote_vm::agent_ephemeral(
                                    &paths.config,
                                    &options,
                                    run_options,
                                    purge,
                                    prompt,
                                    &command,
                                )?
                            } else {
                                remote_vm::run_ephemeral(
                                    &paths.config,
                                    &options,
                                    run_options,
                                    purge,
                                    &command,
                                )?
                            };
                            std::process::exit(code);
                        }
                        RemoteVmCommand::Create {
                            name,
                            image,
                            spec,
                            dry_run,
                            cpus,
                            memory,
                            disk,
                            identity,
                            path,
                            force,
                            reuse,
                            timeout,
                            count,
                            jobs,
                            bootstrap,
                            script,
                            forward_agent,
                            package,
                            network,
                            bridged,
                        } => {
                            let spec = spec
                                .as_deref()
                                .map(remote_vm::load_spec)
                                .transpose()?
                                .unwrap_or_default();
                            let mut packages = spec.packages;
                            packages.extend(package);
                            let mut networks = spec.networks;
                            networks.extend(network);
                            let options = remote_vm::CreateOptions {
                                name: name.clone(),
                                image: image.or(spec.image).unwrap_or_else(|| "lts".into()),
                                cpus: cpus.or(spec.cpus),
                                memory: memory.or(spec.memory),
                                disk: disk.or(spec.disk),
                                identity: identity.or(spec.identity),
                                workspace_path: path
                                    .or(spec.workspace_path)
                                    .unwrap_or_else(|| "hyperlattice-workspace".into()),
                                bootstrap: bootstrap || spec.bootstrap.unwrap_or(false),
                                bootstrap_script: script.or(spec.bootstrap_script),
                                forward_agent: remote_vm::resolve_forward_agent(
                                    forward_agent,
                                    spec.forward_agent,
                                )?,
                                packages,
                                networks,
                                bridged: bridged || spec.bridged.unwrap_or(false),
                                force,
                                reuse,
                                timeout_seconds: timeout.or(spec.timeout_seconds).unwrap_or(90),
                            };
                            let count = count.or(spec.count).unwrap_or(1);
                            let jobs = jobs.or(spec.jobs).unwrap_or(4);
                            if dry_run {
                                let plan = remote_vm::plan_fleet(&paths.config, &options, count)?;
                                println!("{}", serde_json::to_string_pretty(&plan)?);
                                return Ok(());
                            }
                            let created =
                                remote_vm::create_fleet(&paths.config, &options, count, jobs)?;
                            for (vm_name, info) in created {
                                println!(
                                    "Created VM {vm_name} at {}; added remote workspace {vm_name}.",
                                    info.ipv4.join(", ")
                                );
                            }
                        }
                        RemoteVmCommand::Clone {
                            source,
                            name,
                            force,
                            timeout,
                        } => {
                            let info =
                                remote_vm::clone(&paths.config, &source, &name, force, timeout)?;
                            println!(
                                "Cloned VM {source} to {name} at {}; added remote workspace {name}.",
                                info.ipv4.join(", ")
                            );
                        }
                        RemoteVmCommand::Snapshot {
                            name,
                            snapshot,
                            comment,
                        } => {
                            remote_vm::snapshot(&name, snapshot.as_deref(), comment.as_deref())?;
                            println!("Snapshotted VM {name}.");
                        }
                        RemoteVmCommand::Restore {
                            name,
                            snapshot,
                            destructive,
                        } => {
                            remote_vm::restore(&name, &snapshot, destructive)?;
                            println!("Restored VM {name} snapshot {snapshot}.");
                        }
                        RemoteVmCommand::Delete { name, purge } => {
                            let removed = remote_vm::delete(&paths.config, &name, purge)?;
                            if removed {
                                println!("Deleted VM {name} and removed remote workspace {name}.");
                            } else {
                                println!("Deleted VM {name}.");
                            }
                        }
                        RemoteVmCommand::Start { names } => {
                            remote_vm::start(&names)?;
                            println!("Started VMs {}.", names.join(", "));
                        }
                        RemoteVmCommand::Stop { names } => {
                            remote_vm::stop(&names)?;
                            println!("Stopped VMs {}.", names.join(", "));
                        }
                        RemoteVmCommand::Restart { names } => {
                            remote_vm::restart(&names)?;
                            println!("Restarted VMs {}.", names.join(", "));
                        }
                        RemoteVmCommand::Suspend { names } => {
                            remote_vm::suspend(&names)?;
                            println!("Suspended VMs {}.", names.join(", "));
                        }
                        RemoteVmCommand::Wait {
                            names,
                            timeout,
                            skip_cloud_init,
                            jobs,
                            json,
                        } => {
                            let results = remote_vm::wait_many(
                                &paths.config,
                                &names,
                                timeout,
                                !skip_cloud_init,
                                jobs,
                            )?;
                            let mut errors = Vec::new();
                            let mut printed = 0;
                            for result in results {
                                match result {
                                    Ok(info) => {
                                        if json {
                                            println!("{}", serde_json::to_string(&info)?);
                                        } else {
                                            if printed > 0 {
                                                println!();
                                            }
                                            println!("name\t{}", info.name);
                                            println!("state\t{}", info.state);
                                            println!("ipv4\t{}", info.ipv4.join(","));
                                        }
                                        printed += 1;
                                    }
                                    Err(error) => errors.push(error),
                                }
                            }
                            if errors.len() == 1 {
                                return Err(errors.remove(0));
                            }
                            if !errors.is_empty() {
                                let first = errors.remove(0);
                                bail!(
                                    "{} VMs failed to become ready; first error: {first}",
                                    errors.len() + 1
                                );
                            }
                        }
                        RemoteVmCommand::Mount {
                            name,
                            source,
                            target,
                        } => {
                            remote_vm::mount(&name, &source, target.as_deref())?;
                            println!("Mounted {} in VM {name}.", source.display());
                        }
                        RemoteVmCommand::Unmount { name, target } => {
                            remote_vm::unmount(&name, &target)?;
                            println!("Unmounted {} from VM {name}.", target.display());
                        }
                        RemoteVmCommand::Copy {
                            source,
                            destination,
                        } => {
                            remote_vm::copy(&source, &destination)?;
                            println!("Copied {source} to {destination}.");
                        }
                        RemoteVmCommand::Images { filter, json } => {
                            print!(
                                "{}",
                                String::from_utf8_lossy(&remote_vm::images(
                                    filter.as_deref(),
                                    json,
                                )?)
                            );
                        }
                        RemoteVmCommand::Networks { json } => {
                            print!("{}", String::from_utf8_lossy(&remote_vm::networks(json)?));
                        }
                        RemoteVmCommand::List { json } => {
                            let entries = remote_vm::list(&paths.config)?;
                            if json {
                                for entry in entries {
                                    println!("{}", serde_json::to_string(&entry)?);
                                }
                            } else {
                                for entry in entries {
                                    println!(
                                        "{}\t{}\t{}\t{}",
                                        entry.name,
                                        entry.state,
                                        entry.ipv4.join(","),
                                        entry.workspace.as_deref().unwrap_or("-")
                                    );
                                }
                            }
                        }
                        RemoteVmCommand::Status { name, json } => {
                            let info = remote_vm::status(&name)?;
                            if json {
                                println!("{}", serde_json::to_string(&info)?);
                            } else {
                                println!("name\t{}", info.name);
                                println!("state\t{}", info.state);
                                println!("ipv4\t{}", info.ipv4.join(","));
                            }
                        }
                    }
                    return Ok(());
                }
                RemoteCommand::Add {
                    name,
                    host,
                    user,
                    port,
                    path,
                    identity,
                    jump,
                    keepalive,
                    control_persist,
                    forward_agent,
                    force,
                } => {
                    if control_persist == Some(0) {
                        bail!("--control-persist must be at least 1 second");
                    }
                    remote::add(
                        &paths.config,
                        &name,
                        remote::Remote {
                            host,
                            user,
                            port,
                            path,
                            identity,
                            jump,
                            keepalive,
                            control_persist,
                            forward_agent,
                        },
                        force,
                    )?;
                    println!("Added remote {name}");
                    return Ok(());
                }
                RemoteCommand::List { json } => {
                    let remotes = remote::load(&paths.config)?.remotes;
                    let stdout = stdout();
                    let mut out = std::io::BufWriter::new(stdout.lock());
                    for (name, item) in remotes {
                        if json {
                            serde_json::to_writer(
                                &mut out,
                                &serde_json::json!({
                                    "name": name,
                                    "host": item.host,
                                    "user": item.user,
                                    "port": item.port,
                                    "path": item.path,
                                    "identity": item.identity,
                                    "jump": item.jump,
                                    "keepalive": item.keepalive,
                                    "control_persist": item.control_persist,
                                    "forward_agent": item.forward_agent,
                                    "destination": item.destination(),
                                }),
                            )?;
                            out.write_all(
                                b"
",
                            )?;
                        } else {
                            writeln!(out, "{}	{}	{}", name, item.destination(), item.path)?;
                        }
                    }
                    out.flush()?;
                    return Ok(());
                }
                RemoteCommand::Remove { name } => {
                    if remote::remove(&paths.config, &name)? {
                        println!("Removed remote {name}");
                    } else {
                        bail!("no remote named {name}");
                    }
                    return Ok(());
                }
                RemoteCommand::Sync {
                    name,
                    local,
                    delete,
                    exclude,
                    dry_run,
                    download,
                    bwlimit,
                    checksum,
                    partial,
                    stats,
                } => {
                    if bwlimit == Some(0) {
                        bail!("--bwlimit must be at least 1 KiB/s");
                    }
                    let item = remote::get(&paths.config, &name)?;
                    let code = remote::sync(
                        &item, &local, delete, &exclude, dry_run, download, bwlimit, checksum,
                        partial, stats,
                    )?;
                    std::process::exit(code);
                }
                RemoteCommand::Push {
                    name,
                    local,
                    remote: target,
                } => {
                    let item = remote::get(&paths.config, &name)?;
                    let code = remote::push(&item, &local, &target)?;
                    std::process::exit(code);
                }
                RemoteCommand::Pull {
                    name,
                    remote: source,
                    local,
                } => {
                    let item = remote::get(&paths.config, &name)?;
                    let code = remote::pull(&item, &source, &local)?;
                    std::process::exit(code);
                }
                RemoteCommand::Tunnel {
                    name,
                    local,
                    remote: reverse,
                } => {
                    let item = remote::get(&paths.config, &name)?;
                    let code = remote::tunnel(&item, &local, &reverse)?;
                    std::process::exit(code);
                }
                RemoteCommand::Bootstrap { name, script } => {
                    let remote = remote::get(&paths.config, &name)?;
                    let code = remote::bootstrap(&remote, script.as_deref())?;
                    if code == 0 {
                        println!("Bootstrapped Hyperlattice on {name}.");
                    }
                    std::process::exit(code);
                }
                RemoteCommand::Snapshot {
                    name,
                    output,
                    force,
                    exclude,
                } => {
                    let item = remote::get(&paths.config, &name)?;
                    let code = remote::snapshot(&item, &output, force, &exclude)?;
                    if code == 0 {
                        println!("Saved remote snapshot to {}", output.display());
                    }
                    std::process::exit(code);
                }
                RemoteCommand::Restore { name, input } => {
                    let item = remote::get(&paths.config, &name)?;
                    let code = remote::restore(&item, &input)?;
                    if code == 0 {
                        println!("Restored remote snapshot from {}", input.display());
                    }
                    std::process::exit(code);
                }
                RemoteCommand::Shell { name } => {
                    let item = remote::get(&paths.config, &name)?;
                    let code = remote::shell(&item)?;
                    std::process::exit(code);
                }
                RemoteCommand::Doctor { name, json } => {
                    let item = remote::get(&paths.config, &name)?;
                    let report = remote::doctor(&item)?;
                    if json {
                        println!("{}", serde_json::to_string(&report)?);
                    } else {
                        println!("local-ssh\t{}", report.local_ssh);
                        println!("local-rsync\t{}", report.local_rsync);
                        println!("connect\t{}", report.connect);
                        println!("workspace\t{}", report.workspace);
                        println!("remote-rsync\t{}", report.remote_rsync);
                    }
                    std::process::exit(if report.healthy() { 0 } else { 1 });
                }
                RemoteCommand::Agent {
                    name,
                    prompt,
                    local,
                    sync,
                    delete,
                    exclude,
                    download,
                    env,
                    env_file,
                    timeout,
                    exec_args,
                } => {
                    if timeout == Some(0) {
                        bail!("--timeout must be at least 1 second");
                    }
                    let remote = remote::get(&paths.config, &name)?;
                    let code = remote::agent(
                        &remote,
                        remote::RunOptions {
                            local: Some(&local),
                            sync_first: sync,
                            download_back: download,
                            delete,
                            excludes: &exclude,
                            env: &load_remote_env(&env_file, env)?,
                            timeout_seconds: timeout,
                        },
                        &prompt,
                        &exec_args,
                    )?;
                    std::process::exit(code);
                }
                RemoteCommand::RunAll {
                    names,
                    env,
                    env_file,
                    timeout,
                    stop_on_error,
                    jobs,
                    command,
                } => {
                    if !(1..=8).contains(&jobs) {
                        bail!("--jobs must be between 1 and 8");
                    }
                    if timeout == Some(0) {
                        bail!("--timeout must be at least 1 second");
                    }
                    let names: Vec<_> = names.split(',').map(str::trim).collect();
                    if names.is_empty() || names.iter().any(|name| name.is_empty()) {
                        bail!("run-all needs at least one workspace name");
                    }
                    let env = load_remote_env(&env_file, env)?;
                    let remotes = names
                        .iter()
                        .map(|name| remote::get(&paths.config, name))
                        .collect::<Result<Vec<_>>>()?;
                    let run_one = |index: usize| -> Result<i32> {
                        eprintln!("==> {}", names[index]);
                        remote::run(
                            &remotes[index],
                            remote::RunOptions {
                                local: None,
                                sync_first: false,
                                download_back: false,
                                delete: false,
                                excludes: &[],
                                env: &env,
                                timeout_seconds: timeout,
                            },
                            &command,
                        )
                    };
                    if jobs == 1 {
                        let mut result = 0;
                        for index in 0..names.len() {
                            let code = run_one(index)?;
                            if result == 0 {
                                result = code;
                            }
                            if code != 0 && stop_on_error {
                                result = code;
                                break;
                            }
                        }
                        std::process::exit(result);
                    }
                    let next = std::sync::atomic::AtomicUsize::new(0);
                    let stopped = std::sync::atomic::AtomicBool::new(false);
                    let failure = std::sync::atomic::AtomicI32::new(0);
                    std::thread::scope(|scope| -> Result<()> {
                        for _ in 0..jobs.min(names.len()) {
                            scope.spawn(|| {
                                loop {
                                    if stopped.load(std::sync::atomic::Ordering::Relaxed) {
                                        break;
                                    }
                                    let index =
                                        next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    if index >= names.len() {
                                        break;
                                    }
                                    let Ok(code) = run_one(index) else {
                                        stopped.store(true, std::sync::atomic::Ordering::Relaxed);
                                        failure.store(1, std::sync::atomic::Ordering::Relaxed);
                                        break;
                                    };
                                    if code != 0 {
                                        failure.store(code, std::sync::atomic::Ordering::Relaxed);
                                        if stop_on_error {
                                            stopped
                                                .store(true, std::sync::atomic::Ordering::Relaxed);
                                        }
                                    }
                                }
                            });
                        }
                        Ok(())
                    })?;
                    std::process::exit(failure.load(std::sync::atomic::Ordering::Relaxed));
                }
                RemoteCommand::Run {
                    name,
                    local,
                    sync,
                    delete,
                    exclude,
                    download,
                    env,
                    env_file,
                    timeout,
                    command,
                } => {
                    if timeout == Some(0) {
                        bail!("--timeout must be at least 1 second");
                    }
                    let item = remote::get(&paths.config, &name)?;
                    let code = remote::run(
                        &item,
                        remote::RunOptions {
                            local: Some(&local),
                            sync_first: sync,
                            download_back: download,
                            delete,
                            excludes: &exclude,
                            env: &load_remote_env(&env_file, env)?,
                            timeout_seconds: timeout,
                        },
                        &command,
                    )?;
                    std::process::exit(code);
                }
            }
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
        Some(CliCommand::Sessions {
            json,
            archived,
            account,
            project,
            search,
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
                project.id.to_string().eq_ignore_ascii_case(wanted)
                    || project.name.eq_ignore_ascii_case(wanted)
                    || wanted_project_path
                        .as_ref()
                        .is_some_and(|path| project.root == *path)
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
            sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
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
                .map(str::to_ascii_lowercase);
            if search.is_none() && search_arg_empty {
                bail!("--search cannot be empty");
            }
            let mut match_counts = std::collections::HashMap::new();
            if let Some(query) = search {
                if !(1..=32).contains(&jobs) {
                    bail!("--jobs must be between 1 and 32");
                }
                let cache_key = session_search_cache_key(&query, &sessions, args.engine);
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
            let _ = engine.commands.send(EngineCommand::Shutdown);
            for session in sessions {
                let account = snapshot
                    .accounts
                    .iter()
                    .find(|account| account.id == session.account);
                if json {
                    let project = snapshot
                        .projects
                        .iter()
                        .find(|project| project.id == session.project);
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
                    });
                    serde_json::to_writer(&mut out, &row)?;
                    out.write_all(b"\n")?;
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
            for project in projects {
                let sessions = snapshot
                    .sessions
                    .iter()
                    .filter(|session| session.project == project.id)
                    .count();
                let archived = snapshot
                    .sessions
                    .iter()
                    .filter(|session| session.project == project.id && session.archived)
                    .count();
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
        Some(CliCommand::Models { json, account }) => {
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
                    scan_history: true,
                    startup_usage: true,
                    startup_spend: include_spend,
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
                && accounts
                    .iter()
                    .any(|account| account.provider != ProviderId::Devin);
            let spend_deadline = Instant::now() + Duration::from_secs(10);
            let mut spend_complete = !collect_spend;
            let mut token_spend = std::collections::HashMap::new();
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
                            project.id.to_string().eq_ignore_ascii_case(wanted)
                                || project.name.eq_ignore_ascii_case(wanted)
                                || project.root == wanted_path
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
            selected.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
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
                    let Some(content) = read_export_cache(&paths.data, &key) else {
                        return (meta.clone(), None);
                    };
                    let bytes = content.len();
                    let path = output_dir.join(export::filename(&meta.title, meta.id, format));
                    let result = std::fs::write(&path, content).map(|()| (path, bytes));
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
                    Ok(Some(EngineEvent::History { session, events })) => {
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
                                    let content = export::content_as_owned(
                                        events,
                                        &meta.title,
                                        Some(&meta.cwd),
                                        format,
                                    );
                                    let key = export_cache_key(&meta, format.name());
                                    write_export_cache(&data, &key, &content);
                                    let bytes = content.len();
                                    let path = output_dir.join(export::filename(
                                        &meta.title,
                                        session,
                                        format,
                                    ));
                                    std::fs::write(&path, content)
                                        .map(|()| (path, bytes))
                                        .map_err(|error| error.to_string())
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
        Some(CliCommand::Exec {
            prompt,
            session,
            last,
            fork,
            worktree,
            branch,
            account,
            cwd,
            model,
            effort,
            permission,
            timeout,
            output_last_message,
            json,
            image,
            file,
        }) => {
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
                let session = session.map(parse_session).transpose()?;
                let fork = fork.map(parse_session).transpose()?;
                if (session.is_some() || last || fork.is_some()) && cwd.is_some() {
                    bail!("--cwd cannot be used with --session, --last, or --fork; the existing session keeps its working directory");
                }
                if fork.is_some() && (session.is_some() || last) {
                    bail!("--fork cannot be used with --session or --last");
                }
                if worktree && (session.is_some() || last || fork.is_some()) {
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
                Ok((paths, prompt, attachments, cwd, session, last, fork))
            }
            .await;
            let (paths, prompt, attachments, cwd, session, last, fork) = match prepared {
                Ok(prepared) => prepared,
                Err(report) if json => {
                    let code = headless::emit_result(None, "", Some(&report.to_string()), None)?;
                    std::process::exit(code);
                }
                Err(report) => return Err(report),
            };
            let engine = match args.engine {
                EngineKind::Live => live::spawn(LiveOptions {
                    data: paths.data.clone(),
                    adopt: adopt_defaults,
                    workspace: Some(cwd.clone()),
                    scan_history: session.is_some() || last || fork.is_some(),
                    startup_usage: false,
                    startup_spend: false,
                }),
                EngineKind::Fake => fake::spawn(FakeOptions {
                    fixture_root: Some(cwd.clone()),
                    ..FakeOptions::default()
                }),
            };
            let code = headless::run(
                engine,
                headless::ExecOptions {
                    cwd,
                    prompt,
                    attachments,
                    session,
                    last,
                    fork,
                    worktree,
                    branch,
                    account,
                    model,
                    effort,
                    permission,
                    timeout_seconds: timeout,
                    output_last_message,
                    json,
                    prefs_path: paths.prefs(),
                },
            )
            .await?;
            std::process::exit(code);
        }
        None => {}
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
    let (engine, live) = match args.engine {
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
    };
    runtime::run(engine, paths, live, launch).await
}

#[derive(serde::Deserialize, serde::Serialize)]
struct SessionSearchCache {
    version: u32,
    matches: std::collections::BTreeMap<String, usize>,
}

fn session_search_cache_key(query: &str, sessions: &[&SessionMeta], engine: EngineKind) -> String {
    let mut hash = Sha256::new();
    hash.update(b"hyperlattice-session-search-v2\0");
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
    if serde_json::to_writer(&mut file, &cache).is_err()
        || file.persist(session_search_cache_path(data, key)).is_err()
    {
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
        .replace('\\', "\\\\")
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
    let Some(home) = dirs::home_dir() else {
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
            "Unknown account or provider \"{target}\". Pass a provider (claude, codex, devin) or an existing slug (e.g. codex-alt)."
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
            "Unknown account or provider \"{target}\". Pass a provider (claude, codex, devin) or an existing slug (e.g. codex-alt)."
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_search_normalizes_unicode_case_on_both_sides() {
        let event = hl_core::AgentEvent::UserMessage("une école publique".into());
        assert!(hl_core::event_matches_search(&event, "ÉCOLE"));
    }

    #[test]
    fn disposable_vm_run_cli_parses_command_and_options() {
        let args = Args::try_parse_from([
            "hyperlattice",
            "remote",
            "vm",
            "run",
            "--name",
            "builder-job",
            "--sync",
            "--download",
            "--timeout",
            "30",
            "--",
            "cargo",
            "test",
        ])
        .unwrap();
        let Some(CliCommand::Remote {
            command: RemoteCommand::Vm {
                command: vm_command,
            },
        }) = args.command
        else {
            panic!("expected remote vm command");
        };
        let RemoteVmCommand::Run {
            name,
            sync,
            download,
            timeout,
            command,
            ..
        } = *vm_command
        else {
            panic!("expected remote vm run command");
        };
        assert_eq!(name.as_deref(), Some("builder-job"));
        assert!(sync);
        assert!(download);
        assert_eq!(timeout, Some(30));
        assert_eq!(command, ["cargo", "test"]);
    }

    #[test]
    fn disposable_vm_agent_cli_accepts_exec_arguments() {
        let args = Args::try_parse_from([
            "hyperlattice",
            "remote",
            "vm",
            "run",
            "--agent",
            "repair the test failure",
            "--sync",
            "--count",
            "2",
            "--jobs",
            "2",
            "--",
            "--permission",
            "auto",
        ])
        .unwrap();
        let Some(CliCommand::Remote {
            command: RemoteCommand::Vm {
                command: vm_command,
            },
        }) = args.command
        else {
            panic!("expected remote vm command");
        };
        let RemoteVmCommand::Run {
            agent,
            count,
            jobs,
            command,
            ..
        } = *vm_command
        else {
            panic!("expected remote vm run command");
        };
        assert_eq!(agent.as_deref(), Some("repair the test failure"));
        assert_eq!(count, Some(2));
        assert_eq!(jobs, Some(2));
        assert_eq!(command, ["--permission", "auto"]);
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
    fn invalid_since_values_return_errors_instead_of_panicking() {
        for value in ["1日", "9223372036854775807d", "100000000d"] {
            assert!(parse_since(value).is_err(), "{value} should be invalid");
        }
        assert!(parse_since("24h").is_ok());
    }
}

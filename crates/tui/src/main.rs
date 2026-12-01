use clap::{Parser, Subcommand, ValueEnum};
use color_eyre::{
    Result,
    eyre::{bail, eyre},
};
use hl_core::{LoginMethod, ProviderId};
use hl_engine::accounts;
use hl_engine::fake::{self, FakeOptions};
use hl_engine::live::{self, LiveOptions};
use hyperlattice::paths::{Launch, Paths, launch_dir};
use hyperlattice::runtime;
use std::io::{IsTerminal, stdin, stdout};
use std::path::PathBuf;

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
    #[command(subcommand)]
    command: Option<CliCommand>,
}

#[derive(Debug, Subcommand)]
enum CliCommand {
    #[command(about = "Add or connect an account (provider name or account slug)")]
    Login {
        target: String,
        #[arg(long)]
        label: Option<String>,
        #[arg(long, value_enum)]
        method: Option<CliLoginMethod>,
        #[arg(long)]
        api_key: Option<String>,
        #[arg(long)]
        folder: Option<PathBuf>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    color_eyre::install()?;
    let args = Args::parse();
    let adopt_defaults = args.data_dir.is_none();
    if let Some(CliCommand::Login {
        target,
        label,
        method,
        api_key,
        folder,
    }) = args.command
    {
        let paths = Paths::resolve(args.config_dir, args.data_dir)?;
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
    if !stdin().is_terminal() || !stdout().is_terminal() {
        bail!("Hyperlattice requires an interactive terminal. Run it directly from your shell.");
    }
    let paths = Paths::resolve(args.config_dir, args.data_dir)?;
    let (log_writer, _log_guard) = tracing_appender::non_blocking(
        tracing_appender::rolling::never(&paths.data, "hyperlattice.log"),
    );
    tracing_subscriber::fmt()
        .with_writer(log_writer)
        .with_ansi(false)
        .init();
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
    } else {
        LoginMethod::Browser
    };
    let record = if let Some(existing) = profiles.by_slug(&target).cloned() {
        existing
    } else if let Some(provider) = ProviderId::parse(&target) {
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
            let key = api_key
                .filter(|key| !key.trim().is_empty())
                .ok_or_else(|| eyre!("Pass --api-key <key> when using --method api-key"))?;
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

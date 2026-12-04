use clap::{Parser, Subcommand, ValueEnum};
use eyre::{Result, bail, eyre};
use hl_core::{LoginMethod, ProviderId, SessionId};
use hl_engine::accounts;
use hl_engine::fake::{self, FakeOptions};
use hl_engine::live::{self, LiveOptions};
use hyperlattice::headless::{self, Permission as ExecPermission};
use hyperlattice::paths::{Launch, Paths, launch_dir};
use hyperlattice::runtime;
use std::io::{IsTerminal, Read, stdin, stdout};
use std::path::PathBuf;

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
        #[arg(
            long,
            help = "API key (prefer the interactive prompt or HYPERLATTICE_API_KEY)"
        )]
        api_key: Option<String>,
        #[arg(long)]
        folder: Option<PathBuf>,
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

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let adopt_defaults = args.data_dir.is_none();
    match args.command {
        Some(CliCommand::Login {
            target,
            label,
            method,
            api_key,
            folder,
        }) => {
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
                let paths = Paths::resolve(args.config_dir, args.data_dir)?;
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
                    let code = headless::emit_result(None, "", Some(&report.to_string()))?;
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
    let paths = Paths::resolve(args.config_dir, args.data_dir)?;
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
                    let code = headless::emit_result(None, "", Some(message))?;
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

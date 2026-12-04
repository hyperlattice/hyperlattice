use clap::{Parser, Subcommand, ValueEnum};
use eyre::{Result, bail, eyre};
use hl_core::{AccountId, EngineCommand, EngineEvent, LoginMethod, ProviderId, UsageState};
use hl_engine::accounts;
use hl_engine::fake::{self, FakeOptions};
use hl_engine::live::{self, LiveOptions};
use hyperlattice::paths::{Launch, Paths, launch_dir};
use hyperlattice::runtime;
use std::io::{IsTerminal, stdin, stdout};
use std::path::PathBuf;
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
    #[command(about = "Print account quota usage without the UI")]
    Usage {
        #[arg(long, help = "Print newline-delimited JSON")]
        json: bool,
        #[arg(long, help = "Only print usage for an account or provider")]
        account: Option<String>,
        #[arg(long, help = "Include tokens spent in the last 5 hours and 7 days")]
        spend: bool,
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
        Some(CliCommand::Usage {
            json,
            account,
            spend: include_spend,
        }) => {
            let paths = Paths::resolve(args.config_dir, args.data_dir)?;
            let workspace = std::env::current_dir().ok();
            let mut engine = match args.engine {
                EngineKind::Live => live::spawn(LiveOptions {
                    data: paths.data.clone(),
                    adopt: adopt_defaults,
                    workspace,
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
            let mut out = std::io::stdout().lock();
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

fn checking(state: &UsageState) -> bool {
    matches!(state, UsageState::Unavailable(reason) if reason == "Checking usage…")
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

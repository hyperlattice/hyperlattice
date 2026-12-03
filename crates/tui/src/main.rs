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
use std::ffi::OsString;
use std::io::{IsTerminal, stdin, stdout};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EngineKind {
    Live,
    Fake,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CliLoginMethod {
    Browser,
    Acp,
    ApiKey,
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

#[derive(Debug)]
struct Args {
    engine: EngineKind,
    config_dir: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    command: Option<CliCommand>,
}

#[derive(Debug)]
enum CliCommand {
    Login {
        target: String,
        label: Option<String>,
        method: Option<CliLoginMethod>,
        api_key: Option<String>,
        folder: Option<PathBuf>,
    },
}

fn print_help() {
    println!(
        "Interactive terminal for coding agents\n\nUsage: hyperlattice [OPTIONS] [COMMAND]\n\nCommands:\n  login  Add or connect an account (provider name or account slug)\n\nOptions:\n      --engine <ENGINE>        Agent engine: live or fake [default: live]\n      --config-dir <DIR>     Configuration directory\n      --data-dir <DIR>       Data directory\n  -h, --help                 Print help\n  -V, --version              Print version\n\nLogin options:\n      --label <LABEL>        Account label\n      --method <METHOD>      Login method: browser, acp, api-key, cli, or folder\n      --api-key <KEY>        API key\n      --folder <DIR>         Account folder"
    );
}

fn inline_value(arg: &OsString, name: &str) -> Option<OsString> {
    let text = arg.to_str()?;
    text.strip_prefix(name)
        .and_then(|rest| rest.strip_prefix('='))
        .map(OsString::from)
}

fn parse_args() -> Result<Args> {
    parse_from(std::env::args_os().skip(1).collect())
}

fn parse_from(raw: Vec<OsString>) -> Result<Args> {
    let mut engine = EngineKind::Live;
    let mut config_dir = None;
    let mut data_dir = None;
    let mut label = None;
    let mut method = None;
    let mut api_key = None;
    let mut folder = None;
    let mut positional = Vec::new();
    let mut index = 0;
    while index < raw.len() {
        let arg = &raw[index];
        if arg == "--help" || arg == "-h" {
            print_help();
            std::process::exit(0);
        }
        if arg == "--version" || arg == "-V" {
            println!("hyperlattice {}", env!("CARGO_PKG_VERSION"));
            std::process::exit(0);
        }
        let mut value = |name: &str| -> Result<Option<OsString>> {
            if arg == name {
                index += 1;
                return raw
                    .get(index)
                    .cloned()
                    .map(Some)
                    .ok_or_else(|| eyre!("missing value for {name}"));
            }
            Ok(inline_value(arg, name))
        };
        if let Some(value) = value("--engine")? {
            engine = match value.to_str() {
                Some("live" | "live-usage") => EngineKind::Live,
                Some("fake") => EngineKind::Fake,
                _ => bail!("unsupported engine; expected live or fake"),
            };
        } else if let Some(value) = value("--config-dir")? {
            config_dir = Some(PathBuf::from(value));
        } else if let Some(value) = value("--data-dir")? {
            data_dir = Some(PathBuf::from(value));
        } else if let Some(value) = value("--label")? {
            label = Some(value.to_string_lossy().into_owned());
        } else if let Some(value) = value("--method")? {
            method = Some(match value.to_str() {
                Some("browser") => CliLoginMethod::Browser,
                Some("acp") => CliLoginMethod::Acp,
                Some("token" | "api-key") => CliLoginMethod::ApiKey,
                Some("terminal" | "cli") => CliLoginMethod::Cli,
                Some("folder") => CliLoginMethod::Folder,
                _ => bail!("unsupported login method"),
            });
        } else if let Some(value) = value("--api-key")? {
            api_key = Some(value.to_string_lossy().into_owned());
        } else if let Some(value) = value("--folder")? {
            folder = Some(PathBuf::from(value));
        } else if arg.to_string_lossy().starts_with('-') {
            bail!("unknown argument {}", arg.to_string_lossy());
        } else {
            positional.push(arg.clone());
        }
        index += 1;
    }

    let login_options_present =
        label.is_some() || method.is_some() || api_key.is_some() || folder.is_some();
    let command = if positional.is_empty() {
        None
    } else {
        if positional[0] != "login" {
            bail!("unknown command {}", positional[0].to_string_lossy());
        }
        if positional.len() != 2 {
            bail!("usage: hyperlattice login <target> [OPTIONS]");
        }
        Some(CliCommand::Login {
            target: positional[1].to_string_lossy().into_owned(),
            label,
            method,
            api_key,
            folder,
        })
    };
    if command.is_none() && login_options_present {
        bail!("login options require the login command");
    }
    Ok(Args {
        engine,
        config_dir,
        data_dir,
        command,
    })
}

#[tokio::main]
async fn main() -> Result<()> {
    color_eyre::install()?;
    let args = parse_args()?;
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
#[cfg(test)]
mod tests {
    use super::{CliCommand, EngineKind, parse_from};
    use std::ffi::OsString;

    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_engine_and_global_paths() {
        let parsed = parse_from(args(&[
            "--engine",
            "fake",
            "--config-dir=cfg",
            "--data-dir",
            "data",
        ]))
        .unwrap();
        assert_eq!(parsed.engine, EngineKind::Fake);
        assert_eq!(parsed.config_dir, Some("cfg".into()));
        assert_eq!(parsed.data_dir, Some("data".into()));
    }

    #[test]
    fn parses_login_after_global_options() {
        let parsed = parse_from(args(&[
            "--data-dir",
            "data",
            "login",
            "codex",
            "--method=terminal",
            "--label",
            "work",
        ]))
        .unwrap();
        let Some(CliCommand::Login {
            target,
            label,
            method,
            api_key,
            folder,
        }) = parsed.command
        else {
            panic!("expected login command");
        };
        assert_eq!(target, "codex");
        assert_eq!(label.as_deref(), Some("work"));
        assert!(matches!(method, Some(super::CliLoginMethod::Cli)));
        assert_eq!(api_key, None);
        assert_eq!(folder, None);
    }
}

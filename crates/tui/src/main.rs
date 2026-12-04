use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use eyre::{Result, bail, eyre};
use hl_core::{LoginMethod, ProviderId};
use hl_engine::accounts;
use hl_engine::fake::{self, FakeOptions};
use hl_engine::live::{self, LiveOptions};
use hyperlattice::paths::{Launch, Paths, launch_dir};
use hyperlattice::runtime;
use std::io::{IsTerminal, Write, stdin, stdout};
use std::path::{Path, PathBuf};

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
    #[command(about = "Print shell completions", visible_alias = "completions")]
    Completion {
        #[arg(value_enum)]
        shell: clap_complete::Shell,
        #[arg(long, help = "Install completions for bash, fish, or zsh")]
        install: bool,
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
}

#[tokio::main]
async fn main() -> Result<()> {
    clap_complete::CompleteEnv::with_factory(Args::command).complete();
    let args = Args::parse();
    let adopt_defaults = args.data_dir.is_none();
    match args.command {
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

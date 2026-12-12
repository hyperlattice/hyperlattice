use crate::paths::{Paths, display};
use hl_core::{AccountSlot, ProviderId};
use hl_engine::accounts::Profiles;
use std::io::{self, IsTerminal, Read, Write, stdin, stdout};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

const VERSION_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ToolCheck {
    pub name: &'static str,
    pub found: bool,
    pub detail: String,
    pub install: &'static str,
    path: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct AccountCheck {
    pub provider: ProviderId,
    pub label: String,
    pub signed_in: bool,
    pub official_cli_sign_in: bool,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct SetupReport {
    pub version: &'static str,
    pub os: &'static str,
    pub arch: &'static str,
    pub config: PathBuf,
    pub data: PathBuf,
    pub tools: Vec<ToolCheck>,
    pub support: Vec<ToolCheck>,
    pub accounts: Vec<AccountCheck>,
}

pub fn collect(paths: &Paths, adopt: bool) -> SetupReport {
    let profiles = Profiles::load(paths.data.clone(), adopt);
    let records = profiles.accounts().to_vec();
    let mut checked = check_tools(&[
        "codex",
        "claude",
        "devin",
        "cursor",
        "git",
        "gh",
        "npx",
        "claude-agent-acp",
    ]);
    let support = checked.split_off(4);
    let tools = checked;
    let sign_ins: Vec<bool> = std::thread::scope(|scope| {
        let jobs: Vec<_> = records
            .iter()
            .map(|record| {
                let id = record.id;
                let official_cli_sign_in = profiles.adopted(id);
                let provider = record.provider;
                let path = tools
                    .iter()
                    .find(|tool| tool.name == provider.slug())
                    .and_then(|tool| tool.path.as_deref());
                let profiles = &profiles;
                scope.spawn(move || {
                    account_signed_in(profiles, id, provider, official_cli_sign_in, path)
                })
            })
            .collect();
        jobs.into_iter().map(|job| job.join().unwrap()).collect()
    });
    let main = [
        AccountSlot::CodexMain.id(),
        AccountSlot::ClaudeMain.id(),
        AccountSlot::DevinMain.id(),
        AccountSlot::CursorMain.id(),
    ];
    let accounts = records
        .into_iter()
        .zip(sign_ins)
        .filter(|(record, signed_in)| {
            *signed_in || record.custom || record.home.is_some() || main.contains(&record.id)
        })
        .map(|(record, signed_in)| {
            let official_cli_sign_in = profiles.adopted(record.id);
            let detail = if signed_in {
                if official_cli_sign_in {
                    "using the existing CLI login"
                } else {
                    "using a Hyperlattice profile"
                }
            } else {
                "not signed in"
            };
            AccountCheck {
                provider: record.provider,
                label: record.label,
                signed_in,
                official_cli_sign_in,
                detail: detail.into(),
            }
        })
        .collect();
    SetupReport {
        version: env!("CARGO_PKG_VERSION"),
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        config: paths.config.clone(),
        data: paths.data.clone(),
        tools,
        support,
        accounts,
    }
}

pub fn render(report: &SetupReport) -> String {
    let mut out = format!(
        "Hyperlattice setup · {} · {}-{}\n\nFolders\n",
        report.version, report.os, report.arch
    );
    line(&mut out, true, "config", &display(&report.config));
    line(&mut out, true, "data", &display(&report.data));
    out.push_str("\nAgent CLIs\n");
    for tool in &report.tools {
        line(&mut out, tool.found, tool.name, &tool.detail);
        if !tool.found {
            out.push_str(&format!("       install: {}\n", tool.install));
        }
    }
    out.push_str("\nSupport tools\n");
    for tool in &report.support {
        line(&mut out, tool.found, tool.name, &tool.detail);
        if !tool.found {
            out.push_str(&format!("       install: {}\n", tool.install));
        }
    }
    out.push_str("\nAccounts\n");
    for account in &report.accounts {
        let name = format!("{} {}", account.provider.name(), account.label);
        line(&mut out, account.signed_in, &name, &account.detail);
    }
    out.push('\n');
    if ready(report) {
        out.push_str("Ready: start Hyperlattice with `hyperlattice`. You can connect more accounts later with `/accounts`.\n");
    } else if let Some(account) = report.accounts.iter().find(|account| account.signed_in) {
        let launcher = match account.provider {
            ProviderId::Claude => "npx (included with Node.js) or claude-agent-acp",
            provider => provider.slug(),
        };
        out.push_str(&format!("Next: install {launcher} to use your signed-in {} account, then rerun `hyperlattice setup`.\n", account.provider.name()));
    } else if report.tools.iter().any(|tool| tool.found) {
        out.push_str("Next: run `hyperlattice setup` to connect at least one account using an installed agent CLI.\n");
    } else {
        out.push_str("Next: install one agent CLI above, then rerun `hyperlattice setup` to connect at least one account.\n");
    }
    out
}

fn install_missing(
    report: &SetupReport,
    paths: &Paths,
    adopt: bool,
) -> (SetupReport, Option<String>) {
    let missing: Vec<&'static str> = report
        .tools
        .iter()
        .filter(|tool| !tool.found)
        .map(|tool| tool.name)
        .collect();
    for name in &missing {
        eprintln!("Installing {name}...");
    }
    let results: Vec<_> = missing.iter().map(|name| install_agent(name)).collect();
    for (name, result) in missing.into_iter().zip(results) {
        match result {
            Ok(()) => eprintln!("{name} installed."),
            Err(error) => eprintln!("Could not install {name}: {error}"),
        }
    }
    let report = collect(paths, adopt);
    let missing: Vec<&str> = report
        .tools
        .iter()
        .filter(|tool| !tool.found)
        .map(|tool| tool.name)
        .collect();
    let error = (!missing.is_empty()).then(|| {
        format!(
            "could not install missing agent CLIs: {}",
            missing.join(", ")
        )
    });
    (report, error)
}

pub struct RunOptions {
    pub check_only: bool,
    pub json: bool,
    pub install: bool,
    pub strict: bool,
    pub pause_before_launch: bool,
}

pub fn run(paths: Paths, adopt: bool, options: RunOptions) -> io::Result<()> {
    let report = collect(&paths, adopt);
    run_with_report(paths, adopt, options, report)
}

pub fn run_with_report(
    paths: Paths,
    adopt: bool,
    options: RunOptions,
    mut report: SetupReport,
) -> io::Result<()> {
    let RunOptions {
        check_only,
        json,
        install,
        strict,
        pause_before_launch,
    } = options;
    let mut install_error = None;
    if install {
        let (updated, error) = install_missing(&report, &paths, adopt);
        report = updated;
        install_error = error;
    }
    if json {
        let text = serde_json::to_string_pretty(&report).map_err(io::Error::other)?;
        println!("{text}");
        if let Some(error) = install_error {
            return Err(io::Error::other(error));
        }
        return strict_result(&report, strict);
    }
    print!("{}", render(&report));
    if let Some(error) = install_error {
        return Err(io::Error::other(error));
    }
    if check_only || !stdin().is_terminal() || !stdout().is_terminal() {
        return strict_result(&report, strict);
    }
    if !install && report.tools.iter().all(|tool| !tool.found) {
        print!("No agent CLIs are installed. Install them now? [y/N] ");
        io::Write::flush(&mut stdout())?;
        let mut answer = String::new();
        stdin().read_line(&mut answer)?;
        if matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            let (updated, error) = install_missing(&report, &paths, adopt);
            report = updated;
            print!("{}", render(&report));
            if let Some(error) = error {
                eprintln!("{error}. Continuing with the CLIs that are available.");
            }
        }
    }
    let choices: Vec<&AccountCheck> = report
        .accounts
        .iter()
        .filter(|account| {
            !account.signed_in
                && account.official_cli_sign_in
                && report
                    .tools
                    .iter()
                    .any(|tool| tool.name == account.provider.slug() && tool.found)
        })
        .collect();
    if choices.is_empty() {
        if pause_before_launch && !ready(&report) && report.tools.iter().any(|tool| !tool.found) {
            print!("Install an agent CLI above, then press Enter to open Hyperlattice: ");
            io::Write::flush(&mut stdout())?;
            let mut answer = String::new();
            stdin().read_line(&mut answer)?;
        }
        return strict_result(&report, strict);
    }
    println!("\nConnect an account now, or press Enter to finish:");
    for (index, account) in choices.iter().enumerate() {
        println!(
            "  {}. {} ({})",
            index + 1,
            account.provider.name(),
            sign_in_command(account.provider).join(" ")
        );
    }
    print!("Choice: ");
    io::Write::flush(&mut stdout())?;
    let mut answer = String::new();
    stdin().read_line(&mut answer)?;
    let answer = answer.trim();
    if answer.is_empty() {
        return strict_result(&report, strict);
    }
    let Ok(index) = answer.parse::<usize>() else {
        println!("Setup finished without connecting an account.");
        return strict_result(&report, strict);
    };
    let Some(account) = index
        .checked_sub(1)
        .and_then(|index| choices.get(index).copied())
    else {
        println!("Setup finished without connecting an account.");
        return strict_result(&report, strict);
    };
    sign_in(account.provider)?;
    let refreshed = collect(&paths, adopt);
    if refreshed
        .accounts
        .iter()
        .any(|check| check.provider == account.provider && check.signed_in)
    {
        println!(
            "{} is connected. Run `hyperlattice` to start.",
            account.provider.name()
        );
    } else {
        println!(
            "Sign-in finished, but no {} login was found. Run `hyperlattice setup --check` for diagnostics.",
            account.provider.name()
        );
    }
    strict_result(&refreshed, strict)
}

fn install_agent(name: &str) -> Result<(), String> {
    let output = match name {
        "codex" => install_script(
            "https://chatgpt.com/codex/install.sh",
            "https://chatgpt.com/codex/install.ps1",
            "sh",
        ),
        "claude" => install_script(
            "https://claude.ai/install.sh",
            "https://claude.ai/install.ps1",
            "bash",
        ),
        "devin" => install_script(
            "https://cli.devin.ai/install.sh",
            "https://static.devin.ai/cli/setup.ps1",
            "bash",
        ),
        "cursor" => install_script(
            "https://cursor.com/install",
            "https://cursor.com/install?win32=true",
            "bash",
        ),
        _ => return Err("unknown agent CLI".into()),
    }
    .map_err(|error| error.to_string())?;
    std::io::stderr().write_all(&output.stdout).ok();
    std::io::stderr().write_all(&output.stderr).ok();
    if !output.status.success() {
        return Err(format!("the installer exited with {}", output.status));
    }
    if find_tool_executable(name).is_some() {
        Ok(())
    } else {
        Err("the installer finished, but the CLI is still not on PATH".into())
    }
}

#[cfg(not(windows))]
fn install_script(
    unix: &'static str,
    _windows: &'static str,
    shell: &'static str,
) -> io::Result<std::process::Output> {
    Command::new("sh")
        .arg("-c")
        .arg(format!("curl -fsSL {unix} | {shell}"))
        .env("CI", "1")
        .env("CODEX_NON_INTERACTIVE", "1")
        .stdin(std::process::Stdio::null())
        .output()
}

#[cfg(windows)]
fn install_script(
    _unix: &'static str,
    windows: &'static str,
    _shell: &'static str,
) -> io::Result<std::process::Output> {
    Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command"])
        .arg(format!("irm '{windows}' | iex"))
        .env("CI", "1")
        .env("CODEX_NON_INTERACTIVE", "1")
        .stdin(std::process::Stdio::null())
        .output()
}

fn strict_result(report: &SetupReport, strict: bool) -> io::Result<()> {
    if !strict {
        return Ok(());
    }
    if !ready(report) {
        return Err(io::Error::other(
            "no signed-in agent account has its CLI installed",
        ));
    }
    Ok(())
}

fn ready(report: &SetupReport) -> bool {
    let found = |name: &str| {
        report
            .tools
            .iter()
            .chain(&report.support)
            .any(|tool| tool.name == name && tool.found)
    };
    report.accounts.iter().any(|account| {
        account.signed_in
            && match account.provider {
                ProviderId::Codex | ProviderId::Devin | ProviderId::Cursor => {
                    found(account.provider.slug())
                }
                ProviderId::Claude => found("claude-agent-acp") || found("npx"),
            }
    })
}

fn line(out: &mut String, ok: bool, name: &str, detail: &str) {
    let state = if ok { "ok" } else { "missing" };
    out.push_str(&format!("  {state:7} {name:12} {detail}\n"));
}

fn check_tools(names: &[&'static str]) -> Vec<ToolCheck> {
    std::thread::scope(|scope| {
        let jobs: Vec<_> = names
            .iter()
            .map(|name| scope.spawn(|| tool(name)))
            .collect();
        jobs.into_iter().map(|job| job.join().unwrap()).collect()
    })
}

fn find_tool_executable(name: &str) -> Option<PathBuf> {
    if name == "cursor" {
        return find_executable("cursor-agent").or_else(|| find_executable("agent"));
    }
    find_executable(name)
}

fn tool(name: &'static str) -> ToolCheck {
    let Some(path) = find_tool_executable(name) else {
        return ToolCheck {
            name,
            found: false,
            detail: "not found".into(),
            install: install_hint(name),
            path: None,
        };
    };
    ToolCheck {
        name,
        found: true,
        detail: version(&path).unwrap_or_else(|| format!("found at {}", path.display())),
        install: install_hint(name),
        path: Some(path),
    }
}

fn executable_dirs() -> Vec<PathBuf> {
    if let Some(path) = hl_engine::process::path_with_user_bins() {
        return std::env::split_paths(&path).collect();
    }
    std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default()
}

fn find_executable(name: &str) -> Option<PathBuf> {
    for dir in executable_dirs() {
        if cfg!(windows) {
            for extension in ["exe", "cmd", "bat"] {
                let candidate = dir.join(format!("{name}.{extension}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        } else {
            let candidate = dir.join(name);
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(unix)]
fn is_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.is_file()
        && std::fs::metadata(path)
            .map(|meta| meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
}

#[cfg(windows)]
fn is_executable(path: &std::path::Path) -> bool {
    path.is_file()
}

fn command_output(path: &std::path::Path, args: &[&str]) -> Option<std::process::Output> {
    let capture = tempfile::NamedTempFile::new().ok()?;
    let stdout = capture.reopen().ok()?;
    let mut child = Command::new(path)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(stdout))
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + VERSION_TIMEOUT;
    loop {
        match child.try_wait().ok()? {
            Some(status) => {
                let mut stdout = Vec::new();
                capture.reopen().ok()?.read_to_end(&mut stdout).ok()?;
                return Some(std::process::Output {
                    status,
                    stdout,
                    stderr: Vec::new(),
                });
            }
            None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            None => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn version(path: &std::path::Path) -> Option<String> {
    let output = command_output(path, &["--version"])?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let version = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    Some(format!("{} · {}", path.display(), version))
}

fn account_signed_in(
    profiles: &Profiles,
    id: hl_core::AccountId,
    provider: ProviderId,
    official: bool,
    path: Option<&std::path::Path>,
) -> bool {
    profiles.credentials_present(id)
        || official && path.is_some_and(|path| cli_signed_in(provider, path))
}

fn cli_signed_in(provider: ProviderId, path: &std::path::Path) -> bool {
    match provider {
        ProviderId::Codex => {
            command_output(path, &["login", "status"]).is_some_and(|output| output.status.success())
        }
        ProviderId::Claude => {
            std::env::var_os("ANTHROPIC_API_KEY").is_some_and(|key| !key.is_empty())
                || command_output(path, &["auth", "status", "--json"])
                    .filter(|output| output.status.success())
                    .and_then(|output| {
                        serde_json::from_slice::<serde_json::Value>(&output.stdout).ok()
                    })
                    .is_some_and(|status| status["loggedIn"].as_bool() == Some(true))
        }
        ProviderId::Cursor => {
            std::env::var_os("CURSOR_API_KEY").is_some_and(|key| !key.is_empty())
                || std::env::var_os("CURSOR_AUTH_TOKEN").is_some_and(|key| !key.is_empty())
                || command_output(path, &["status", "--format", "json"]).is_some_and(|output| {
                    if let Ok(status) = serde_json::from_slice::<serde_json::Value>(&output.stdout)
                    {
                        status["isAuthenticated"].as_bool() == Some(true)
                            || status["status"]
                                .as_str()
                                .is_some_and(|value| value.eq_ignore_ascii_case("authenticated"))
                    } else {
                        let text = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
                        text.contains("logged in") && !text.contains("not logged in")
                    }
                })
        }
        ProviderId::Devin => false,
    }
}

fn install_hint(name: &str) -> &'static str {
    if cfg!(windows) {
        match name {
            "codex" => "irm https://chatgpt.com/codex/install.ps1 | iex",
            "claude" => "irm https://claude.ai/install.ps1 | iex",
            "devin" => "irm https://static.devin.ai/cli/setup.ps1 | iex",
            "cursor" => "irm 'https://cursor.com/install?win32=true' | iex",
            "git" => "winget install Git.Git",
            "gh" => "winget install GitHub.cli",
            "npx" => "install Node.js from https://nodejs.org/",
            _ => "install the tool and reopen the terminal",
        }
    } else {
        match name {
            "codex" => "curl -fsSL https://chatgpt.com/codex/install.sh | sh",
            "claude" => "curl -fsSL https://claude.ai/install.sh | bash",
            "devin" => "curl -fsSL https://cli.devin.ai/install.sh | bash",
            "cursor" => "curl -fsSL https://cursor.com/install | bash",
            "git" => "install Git with your OS package manager",
            "gh" => "install GitHub CLI from https://cli.github.com/",
            "npx" => "install Node.js from https://nodejs.org/",
            _ => "install the tool and reopen the terminal",
        }
    }
}

fn sign_in_command(provider: ProviderId) -> Vec<&'static str> {
    match provider {
        ProviderId::Codex => vec!["codex", "login", "--device-auth"],
        ProviderId::Claude => vec!["claude", "auth", "login"],
        ProviderId::Devin => vec!["devin", "auth", "login"],
        ProviderId::Cursor => vec!["agent", "login"],
    }
}

fn sign_in(provider: ProviderId) -> io::Result<()> {
    let args = sign_in_command(provider);
    let Some(program) = provider
        .cli_binaries()
        .iter()
        .find_map(|binary| find_executable(binary))
    else {
        return Ok(());
    };
    println!("Running {}...", args.join(" "));
    let status = Command::new(program).args(&args[1..]).status()?;
    if !status.success() {
        println!("{} sign-in did not finish.", provider.name());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_gives_machine_specific_next_steps() {
        let report = SetupReport {
            version: "test",
            os: "test",
            arch: "test",
            config: PathBuf::from("/tmp/config"),
            data: PathBuf::from("/tmp/data"),
            tools: vec![ToolCheck {
                name: "codex",
                found: false,
                detail: "not found".into(),
                install: "install codex",
                path: None,
            }],
            support: Vec::new(),
            accounts: vec![AccountCheck {
                provider: ProviderId::Codex,
                label: "Main".into(),
                signed_in: false,
                official_cli_sign_in: true,
                detail: "not signed in".into(),
            }],
        };
        let text = render(&report);
        assert!(text.contains("install: install codex"));
        assert!(text.contains("rerun `hyperlattice setup`"));
        assert!(text.contains("connect at least one account"));
    }

    #[cfg(unix)]
    #[test]
    fn cli_status_detects_non_file_credentials() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let codex = dir.path().join("codex");
        std::fs::write(
            &codex,
            r#"#!/bin/sh
test "$1 $2" = 'login status'
"#,
        )
        .unwrap();
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(cli_signed_in(ProviderId::Codex, &codex));

        let claude = dir.path().join("claude");
        std::fs::write(
            &claude,
            r#"#!/bin/sh
test "$1 $2 $3" = 'auth status --json' && printf '{"loggedIn":true}'
"#,
        )
        .unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(cli_signed_in(ProviderId::Claude, &claude));
    }

    #[cfg(unix)]
    #[test]
    fn command_output_does_not_wait_for_inherited_stdout_descendants() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("wrapped-cli");
        std::fs::write(
            &cli,
            r#"#!/bin/sh
printf 'wrapped version\n'
sh -c 'sleep 6' &
exit 0
"#,
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        let started = Instant::now();
        let output = command_output(&cli, &[]).unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout), "wrapped version\n");
        assert!(started.elapsed() < VERSION_TIMEOUT);
    }

    fn check(name: &'static str, found: bool) -> ToolCheck {
        ToolCheck {
            name,
            found,
            detail: if found { "found" } else { "not found" }.into(),
            install: "install",
            path: None,
        }
    }

    #[test]
    fn strict_needs_one_runnable_signed_in_provider() {
        let report = SetupReport {
            version: "test",
            os: "test",
            arch: "test",
            config: PathBuf::from("/tmp/config"),
            data: PathBuf::from("/tmp/data"),
            tools: vec![
                check("codex", true),
                check("claude", false),
                check("devin", false),
            ],
            support: Vec::new(),
            accounts: vec![AccountCheck {
                provider: ProviderId::Codex,
                label: "Main".into(),
                signed_in: true,
                official_cli_sign_in: true,
                detail: "signed in".into(),
            }],
        };
        assert!(render(&report).contains("Ready:"));
        assert!(!render(&report).contains("Next:"));
        assert!(strict_result(&report, true).is_ok());
    }

    #[test]
    fn strict_needs_a_claude_launcher() {
        let account = AccountCheck {
            provider: ProviderId::Claude,
            label: "Main".into(),
            signed_in: true,
            official_cli_sign_in: true,
            detail: "signed in".into(),
        };
        let mut report = SetupReport {
            version: "test",
            os: "test",
            arch: "test",
            config: PathBuf::from("/tmp/config"),
            data: PathBuf::from("/tmp/data"),
            tools: vec![check("claude", true)],
            support: vec![check("npx", false), check("claude-agent-acp", false)],
            accounts: vec![account.clone()],
        };
        assert!(strict_result(&report, true).is_err());
        assert!(render(&report).contains("install npx"));
        assert!(!render(&report).contains("Ready:"));
        report.support[0].found = true;
        assert!(render(&report).contains("Ready:"));
        assert!(strict_result(&report, true).is_ok());
        report.support[0].found = false;
        report.support[1].found = true;
        assert!(strict_result(&report, true).is_ok());
    }

    #[test]
    fn sign_in_commands_use_the_official_cli_flows() {
        assert_eq!(
            sign_in_command(ProviderId::Codex),
            ["codex", "login", "--device-auth"]
        );
        assert_eq!(
            sign_in_command(ProviderId::Claude),
            ["claude", "auth", "login"]
        );
        assert_eq!(
            sign_in_command(ProviderId::Devin),
            ["devin", "auth", "login"]
        );
        assert_eq!(sign_in_command(ProviderId::Cursor), ["agent", "login"]);
    }

    #[test]
    fn strict_accepts_signed_in_cursor_with_cli_installed() {
        let report = SetupReport {
            version: "test",
            os: "test",
            arch: "test",
            config: PathBuf::from("/tmp/config"),
            data: PathBuf::from("/tmp/data"),
            tools: vec![check("cursor", true)],
            support: Vec::new(),
            accounts: vec![AccountCheck {
                provider: ProviderId::Cursor,
                label: "Main".into(),
                signed_in: true,
                official_cli_sign_in: true,
                detail: "using the existing CLI login".into(),
            }],
        };
        assert!(strict_result(&report, true).is_ok());
    }
}

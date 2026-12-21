//! Install only on request. An unavailable daemon must never strand an agent.
use crate::{daemon_cli::home, paths::Paths};
use clap::{Subcommand, ValueEnum};
use eyre::{Result, bail, eyre};
use hl_daemon::{
    client::Client,
    protocol::{AgentCall, AgentReply, Call, Caller},
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Debug, Subcommand)]
pub enum HooksCommand {
    /// List installed Hyperlattice hooks.
    Status,
    /// Add a user-level pre-write hook to one tool.
    Install { tool: Tool },
    /// Remove the chosen hook, or all Hyperlattice hooks if omitted.
    Remove { tool: Option<Tool> },
    #[command(hide = true)]
    Check { tool: Tool },
}

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
pub enum Tool {
    Claude,
    Codex,
    Cursor,
    Devin,
    Pi,
}

const PI: &str = include_str!("pi.ts");

impl Tool {
    fn path(self) -> Result<PathBuf> {
        let root = dirs::home_dir().ok_or_else(|| eyre!("No home directory found"))?;
        Ok(match self {
            Self::Claude => std::env::var_os("CLAUDE_CONFIG_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| root.join(".claude"))
                .join("settings.json"),
            Self::Codex => std::env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| root.join(".codex"))
                .join("hooks.json"),
            Self::Cursor => root.join(".cursor/hooks.json"),
            #[cfg(windows)]
            Self::Devin => dirs::config_dir()
                .ok_or_else(|| eyre!("No roaming configuration directory found"))?
                .join("devin/config.json"),
            #[cfg(not(windows))]
            Self::Devin => root.join(".config/devin/config.json"),
            Self::Pi => std::env::var_os("PI_CODING_AGENT_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| root.join(".pi/agent"))
                .join("extensions/hyperlattice.ts"),
        })
    }

    fn entry(self) -> Value {
        let name = self
            .to_possible_value()
            .unwrap_or_else(|| unreachable!("all tools are selectable"))
            .get_name()
            .to_owned();
        let command = format!("hyperlattice hooks check {name}");
        let matcher = match self {
            Self::Claude => "^(Edit|Write|MultiEdit|NotebookEdit)$",
            Self::Codex => "^(apply_patch|Edit|Write)$",
            Self::Cursor => return json!({"matcher":"Write|Delete","command":command}),
            Self::Devin => "edit|write|create_file|str_replace",
            Self::Pi => unreachable!("Pi uses an extension"),
        };
        json!({"matcher":matcher,"hooks":[{"type":"command","command":command}]})
    }
}

/// Hooks call `hyperlattice` by name. Another version there may not know the command, and some
/// tools take its error for a refusal and block every write.
fn check_path() -> Result<()> {
    let program = format!("hyperlattice{}", std::env::consts::EXE_SUFFIX);
    let folders = std::env::var_os("PATH").unwrap_or_default();
    let found = std::env::split_paths(&folders)
        .map(|folder| folder.join(&program))
        .find(|path| path.is_file());
    let this = std::env::current_exe()?;
    match found {
        Some(found) if same_program(&found, &this)? => Ok(()),
        Some(found) => bail!(
            "{} is a different version. Replace it with {}, then try again",
            found.display(),
            this.display()
        ),
        None => bail!("Add {} to your PATH, then try again", this.display()),
    }
}

fn same_program(a: &Path, b: &Path) -> Result<bool> {
    Ok(a.canonicalize()? == b.canonicalize()?
        || (a.metadata()?.len() == b.metadata()?.len() && fs::read(a)? == fs::read(b)?))
}

fn save(path: &Path, content: &str) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| eyre!("Missing configuration folder"))?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(content.as_bytes())?;
    if let Ok(meta) = path.metadata() {
        file.as_file().set_permissions(meta.permissions())?
    }
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

fn configure(tool: Tool, install: Option<bool>) -> Result<()> {
    let path = tool.path()?;
    let original = match fs::read_to_string(&path) {
        Ok(s) => Some(s),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    if install.is_some() && path.is_symlink() {
        bail!("Refusing to replace a symlink at {}", path.display())
    }
    let installed = if tool == Tool::Pi {
        let ours = original
            .as_deref()
            .is_some_and(|s| s.replace("\r\n", "\n") == PI.replace("\r\n", "\n"));
        match (install, original.is_some(), ours) {
            (Some(true), false, _) => save(&path, PI)?,
            (Some(false), _, true) => fs::remove_file(&path)?,
            (Some(_), true, false) => bail!(
                "The Pi extension has local changes. Review {}",
                path.display()
            ),
            _ => {}
        }
        ours
    } else {
        let mut config: Value = match original {
            Some(s) => serde_json::from_str(s.trim_start_matches('\u{feff}'))?,
            None => json!({}),
        };
        let obj = config
            .as_object_mut()
            .ok_or_else(|| eyre!("Expected an object in {}", path.display()))?;
        if tool == Tool::Cursor && obj.entry("version").or_insert(json!(1)) != &json!(1) {
            bail!("Unsupported Cursor hook version")
        }
        let hooks = obj
            .entry("hooks")
            .or_insert(json!({}))
            .as_object_mut()
            .ok_or_else(|| eyre!("Expected a hooks object"))?;
        let event = if tool == Tool::Cursor {
            "preToolUse"
        } else {
            "PreToolUse"
        };
        let entries = hooks
            .entry(event)
            .or_insert(json!([]))
            .as_array_mut()
            .ok_or_else(|| eyre!("Expected an array of hooks"))?;
        let entry = tool.entry();
        let found = entries.contains(&entry);
        if let Some(enable) = install
            && found != enable
        {
            if enable {
                entries.push(entry)
            } else {
                entries.retain(|item| item != &entry)
            }
            save(
                &path,
                &format!("{}\n", serde_json::to_string_pretty(&config)?),
            )?;
        }
        found
    };
    println!(
        "{tool:?} {} ({})",
        if install.unwrap_or(installed) {
            "installed"
        } else {
            "absent"
        },
        path.display()
    );
    Ok(())
}

fn writes(input: &Value) -> Vec<PathBuf> {
    let mut paths: Vec<_> = [
        "file_path",
        "path",
        "filePath",
        "notebook_path",
        "target_file",
        "relative_workspace_path",
    ]
    .into_iter()
    .filter_map(|name| input[name].as_str())
    .filter(|p| !p.is_empty())
    .map(PathBuf::from)
    .collect();
    if let Some(patch) = input["command"]
        .as_str()
        .or_else(|| input["patch"].as_str())
        .or_else(|| input.as_str())
    {
        for line in patch.lines() {
            if let Some(path) = [
                "*** Add File: ",
                "*** Delete File: ",
                "*** Update File: ",
                "*** Move to: ",
            ]
            .iter()
            .find_map(|prefix| line.strip_prefix(prefix))
            {
                paths.push(PathBuf::from(path.trim()))
            }
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

async fn check(paths: &Paths, tool: Tool) -> Result<AgentReply> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take(8 * 1024 * 1024)
        .read_to_end(&mut bytes)?;
    let data: Value = serde_json::from_slice(&bytes)?;
    let files = writes(&data["tool_input"]);
    if files.is_empty() {
        return Ok(AgentReply::default());
    }
    let cwd = data["cwd"]
        .as_str()
        .or_else(|| data["workspace_roots"].get(0)?.as_str())
        .map(PathBuf::from)
        .unwrap_or(std::env::current_dir()?);
    let native_id = ["session_id", "conversation_id", "thread_id"]
        .iter()
        .find_map(|key| data[*key].as_str())
        .map(str::to_owned);
    let caller = Caller { cwd, native_id };
    let call = AgentCall::CheckWrite {
        paths: files,
        can_pass_text: tool == Tool::Claude,
    };
    let mut client = Client::connect(&home(paths)).await?;
    Ok(client.call(Call::Agent { caller, call }).await?)
}

fn respond(tool: Tool, reply: AgentReply) {
    let AgentReply { text, warn } = reply;
    match tool {
        Tool::Pi if warn => println!("{text}"),
        Tool::Cursor => {
            if warn {
                println!(
                    "{}",
                    json!({"permission":"deny","agent_message":text,"user_message":text})
                )
            } else {
                println!("{}", json!({"permission":"allow"}))
            }
        }
        Tool::Devin if warn => {
            eprintln!("{text}");
            std::process::exit(2)
        }
        _ if warn => println!(
            "{}",
            json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":text}})
        ),
        Tool::Claude if !text.is_empty() => println!(
            "{}",
            json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","additionalContext":text}})
        ),
        _ => {}
    }
}

pub async fn run(paths: &Paths, command: HooksCommand) -> Result<()> {
    match command {
        HooksCommand::Install { tool } => {
            check_path()?;
            configure(tool, Some(true))?
        }
        HooksCommand::Remove { tool: Some(tool) } => configure(tool, Some(false))?,
        HooksCommand::Check { tool } => {
            let reply = tokio::time::timeout(Duration::from_secs(3), check(paths, tool))
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default();
            respond(tool, reply)
        }
        other => {
            let mut errors = Vec::new();
            for &tool in Tool::value_variants() {
                if let Err(e) = configure(
                    tool,
                    matches!(other, HooksCommand::Remove { .. }).then_some(false),
                ) {
                    errors.push(format!("{tool:?} {e}"))
                }
            }
            if !errors.is_empty() {
                bail!("{}", errors.join("\n"))
            }
        }
    }
    Ok(())
}

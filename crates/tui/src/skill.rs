use clap::Subcommand;
use eyre::Result;
use std::path::{Path, PathBuf};

#[derive(Debug, Subcommand)]
pub enum SkillCommand {
    #[command(about = "Install or print the Hyperlattice orchestrator agent skill")]
    Setup {
        #[arg(
            long,
            help = "Write the skill into this directory instead of Hyperlattice data"
        )]
        dir: Option<PathBuf>,
        #[arg(long, help = "Print the skill instead of writing it")]
        print: bool,
        #[arg(long, help = "Replace differing existing skill files")]
        force: bool,
    },
}

const SKILL: &str = r#"---
name: hyperlattice-orchestrator
description: Coordinate parallel software workers through Hyperlattice orchestration MCP tools. Use when asked to delegate implementation work, supervise worker agents, collect their results, or cancel workers.
---

# Hyperlattice orchestrator

Use the `hyperlattice` MCP server for worker lifecycle operations. If the server is not configured, use this MCP server definition or the client's equivalent:

```json
{
  "mcpServers": {
    "hyperlattice": {
      "command": "hyperlattice",
      "args": ["mcp-server"]
    }
  }
}
```

## Workflow

1. Create or reuse a run with `orchestrate_init` when no suitable run exists.
2. Spawn focused workers with `orchestrate_spawn`. Give each worker one label, prompt, and disjoint ownership glob set. Use worktrees for workers that edit the same repository.
3. Supervise with `orchestrate_status` or `orchestrate_list`. Use `orchestrate_events` with its returned cursor for incremental updates; do not reread the full event log.
4. Collect exact output with `orchestrate_read`. Prefer bounded tails unless the complete execution events are required.
5. Steer active structured or PTY workers with `orchestrate_send`; wait with `orchestrate_wait` only when the next step depends on completion.
6. Cancel abandoned or conflicting workers promptly with `orchestrate_cancel`.

## Safety and coordination

- Keep worker ownership disjoint. Before spawning overlapping workers, split the task by file, crate, or subsystem.
- Treat `waiting_for_approval` and `waiting_for_input` as blocked states requiring user or orchestrator action.
- Do not use interactive attach tools from MCP; attachment is a human terminal operation.
- Preserve returned cursors exactly. Event cursors are scoped to one run and reset only when the run changes.
- Prefer structured workers for Hyperlattice, Claude, Codex, Devin, and Cursor when exact turn state matters. Use PTY workers for interactive CLIs or commands that are not structured providers.
"#;

const MCP_CONFIG: &str = r#"{
  "mcpServers": {
    "hyperlattice": {
      "command": "hyperlattice",
      "args": ["mcp-server"]
    }
  }
}
"#;

fn mcp_config(config: &Path, data: &Path, explicit_config: bool, explicit_data: bool) -> String {
    if !explicit_config && !explicit_data {
        return MCP_CONFIG.to_owned();
    }
    let mut args = Vec::new();
    if explicit_config {
        args.push("--config-dir".into());
        args.push(config.to_string_lossy().into_owned());
    }
    if explicit_data {
        args.push("--data-dir".into());
        args.push(data.to_string_lossy().into_owned());
    }
    args.push("mcp-server".into());
    let value = serde_json::json!({
        "mcpServers": {
            "hyperlattice": {
                "command": "hyperlattice",
                "args": args,
            }
        }
    });
    format!("{}\n", serde_json::to_string_pretty(&value).unwrap())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InstallState {
    Missing,
    Identical,
    Different,
}

fn install_state(path: &Path, contents: &str) -> Result<InstallState> {
    if !path.exists() {
        return Ok(InstallState::Missing);
    }
    if std::fs::read_to_string(path)? == contents {
        Ok(InstallState::Identical)
    } else {
        Ok(InstallState::Different)
    }
}

fn write_install_file(path: &Path, contents: &str, replace: bool) -> Result<()> {
    use std::io::Write as _;
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(mut file) => return Ok(file.write_all(contents.as_bytes())?),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let existing = std::fs::read_to_string(path)?;
    if existing == contents {
        return Ok(());
    }
    if !replace {
        eyre::bail!("{} changed during skill installation", path.display());
    }
    std::fs::write(path, contents)?;
    Ok(())
}

pub fn run(
    config: &Path,
    data: &Path,
    explicit_config: bool,
    explicit_data: bool,
    command: SkillCommand,
) -> Result<()> {
    match command {
        SkillCommand::Setup { dir, print, force } => {
            if print {
                print!("{SKILL}");
                return Ok(());
            }
            let dir = dir.unwrap_or_else(|| data.join("skills").join("hyperlattice-orchestrator"));
            std::fs::create_dir_all(&dir)?;
            let skill = dir.join("SKILL.md");
            let config_path = dir.join("mcp.json");
            let config_contents = mcp_config(config, data, explicit_config, explicit_data);
            let states = [
                install_state(&skill, SKILL)?,
                install_state(&config_path, &config_contents)?,
            ];
            if !force && states.contains(&InstallState::Different) {
                eyre::bail!(
                    "skill files already exist with different contents in {}; pass --force to replace them",
                    dir.display()
                );
            }
            write_install_file(&skill, SKILL, force)?;
            write_install_file(&config_path, &config_contents, force)?;
            println!("skill\t{}", skill.display());
            println!("mcp_config\t{}", config_path.display());
            println!(
                "Configure the lead agent with the MCP server definition in mcp.json, then give it SKILL.md as the hyperlattice-orchestrator skill."
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_documents_the_mcp_tools() {
        for text in [
            "orchestrate_spawn",
            "orchestrate_status",
            "orchestrate_send",
            "orchestrate_read",
            "orchestrate_wait",
            "orchestrate_cancel",
            "orchestrate_events",
        ] {
            assert!(SKILL.contains(text));
        }
        assert!(MCP_CONFIG.contains("mcp-server"));
    }

    #[test]
    fn custom_paths_are_embedded_in_the_mcp_config() {
        let text = mcp_config(Path::new("/tmp/demo"), Path::new("/tmp/demo"), true, true);
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            value["mcpServers"]["hyperlattice"]["args"],
            serde_json::json!([
                "--config-dir",
                "/tmp/demo",
                "--data-dir",
                "/tmp/demo",
                "mcp-server"
            ])
        );
    }

    #[test]
    fn reinstall_rejects_different_files_without_force() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        run(
            root,
            root,
            false,
            false,
            SkillCommand::Setup {
                dir: Some(root.into()),
                print: false,
                force: false,
            },
        )
        .unwrap();
        std::fs::write(root.join("mcp.json"), "customized").unwrap();
        assert!(
            run(
                root,
                root,
                false,
                false,
                SkillCommand::Setup {
                    dir: Some(root.into()),
                    print: false,
                    force: false,
                }
            )
            .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(root.join("mcp.json")).unwrap(),
            "customized"
        );
        run(
            root,
            root,
            false,
            false,
            SkillCommand::Setup {
                dir: Some(root.into()),
                print: false,
                force: true,
            },
        )
        .unwrap();
        assert!(
            std::fs::read_to_string(root.join("mcp.json"))
                .unwrap()
                .contains("mcp-server")
        );
    }
}

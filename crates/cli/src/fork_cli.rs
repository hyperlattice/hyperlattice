//! `hyperlattice fork`: continues a thread, usually another person's, in a tool of your own.

use crate::daemon_cli::{find, home, visible};
use crate::paths::Paths;
use clap::{Args, ValueEnum};
use eyre::{Context as _, Result, bail, eyre};
use hl_core::{Machine, Thread, Worktree};
use hl_daemon::client::Client;
use hl_daemon::git::find_worktree;
use hl_daemon::protocol::{Call, Forked};
use hl_engine::handoff::{
    self, BRIEFING, BRIEFING_FOLDER, RestoreOptions, RestoreSummary, SharedChange,
};
use std::path::{Path, PathBuf};

#[derive(Debug, Args)]
pub struct ForkArgs {
    #[arg(help = "The start of a thread's ID, or part of its title")]
    thread: String,
    #[arg(
        long,
        value_name = "FOLDER",
        help = "Your clone of the repository. Found by itself if an agent worked there before"
    )]
    into: Option<PathBuf>,
    #[arg(long, value_enum, help = "Print the command that starts this tool")]
    tool: Option<AgentTool>,
    #[arg(long, help = "Show what would happen without creating a worktree")]
    dry_run: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum AgentTool {
    Claude,
    Codex,
    Cursor,
}

impl AgentTool {
    fn program(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Cursor => "cursor-agent",
        }
    }
}

pub async fn run(paths: &Paths, args: ForkArgs) -> Result<()> {
    let mut client = Client::connect(&home(paths)).await?;
    let threads: Vec<Thread> = client.call(Call::Threads).await?;
    let thread = find(&threads, &args.thread)?;
    let trees: Vec<Worktree> = client.call(Call::Worktrees).await?;
    let clones = clones(thread, &trees, args.into.as_deref())?;

    let forked: Forked = client.call(Call::Fork { thread: thread.id }).await?;
    let (manifest, sections) = handoff::inspect(&forked.package).map_err(|error| eyre!(error))?;
    let head = &manifest.workspace.head;
    let Some(clone) = clones
        .iter()
        .find(|clone| handoff::commit_exists(clone, head))
    else {
        let machines: Vec<Machine> = client.call(Call::Machines).await?;
        let owner = machines
            .into_iter()
            .find(|machine| machine.id == thread.machine)
            .map_or("the owner".into(), |machine| {
                visible(&machine.owner.unwrap_or(machine.name))
            });
        bail!(
            "{} does not have commit {}, which this work starts from.\n\
             Run `git -C \"{}\" fetch --all` and try again. If that does not help, ask {owner} \
             to push it.",
            clones[0].display(),
            &head[..12],
            clones[0].display(),
        );
    };
    let data = std::path::absolute(&paths.data)?;
    let target = data.join("handoffs/worktrees").join(&manifest.id);
    let title = visible(&thread.title);

    if args.dry_run {
        println!("Would continue \"{title}\" in a new worktree.");
        println!("Clone:   {}", clone.display());
        println!("Commit:  {}", &head[..12]);
        println!("Package: {}", forked.package.display());
        if let Some(files) =
            handoff::shared_files(&forked.package, &sections).map_err(|error| eyre!(error))?
        {
            println!("\nChanges to apply:");
            for file in files {
                let kind = match file.change {
                    SharedChange::Added(_) => "added",
                    SharedChange::Modified(_) => "modified",
                    SharedChange::Deleted => "deleted",
                };
                println!("  {kind:8}  {}", file.path);
            }
        }
        print_missing(&manifest.warnings);
        return Ok(());
    }

    let restored = handoff::restore(
        &forked.package,
        &RestoreOptions {
            target,
            repository: Some(clone.clone()),
            cache_dir: data.join("handoffs/repositories"),
            transcript_dir: data.join("handoffs/transcripts"),
            force: false,
        },
    )
    .map_err(|error| eyre!(error))?;
    let worktree = restored.worktree.display();
    let mut missing = forked.missing;
    // The package lists its own gaps, and restoring adds what did not fit.
    for warning in &restored.warnings {
        if !missing.contains(warning) {
            missing.push(warning.clone());
        }
    }
    write_briefing(&forked.package, &restored, &missing)
        .with_context(|| format!("the work is in {worktree}, but without its briefing"))?;

    println!("Copied \"{title}\" into a new worktree.");
    println!("Folder: {worktree}");
    println!("Branch: {}", visible(&restored.branch));
    print_missing(&missing);
    let prompt = format!("Read {BRIEFING_FOLDER}/{BRIEFING} and continue that work.");
    match args.tool {
        Some(tool) => {
            println!("\nTo continue:\n  cd \"{worktree}\"");
            println!("  {} \"{prompt}\"", tool.program());
        }
        None => println!("\nTo continue, start your agent in that folder and tell it:\n  {prompt}"),
    }
    Ok(())
}

/// The folders on this machine that may hold the commit the thread started from.
fn clones(thread: &Thread, trees: &[Worktree], into: Option<&Path>) -> Result<Vec<PathBuf>> {
    if let Some(folder) = into {
        let folder = std::path::absolute(folder)?;
        let Some(root) = find_worktree(&folder) else {
            bail!("{} is not in a Git repository", folder.display());
        };
        return Ok(vec![root]);
    }
    let Some(repo) = thread
        .worktrees
        .first()
        .and_then(|id| trees.iter().find(|tree| tree.id == *id))
        .map(|tree| &tree.repo)
    else {
        bail!("this thread has not worked in a Git repository");
    };
    let found: Vec<PathBuf> = trees
        .iter()
        .filter(|tree| tree.repo.id == repo.id)
        .filter_map(|tree| tree.path.clone())
        .filter(|path| path.is_dir())
        .collect();
    if found.is_empty() {
        bail!(
            "no clone of {} is known on this machine; pass its folder with --into",
            visible(&repo.name)
        );
    }
    Ok(found)
}

fn print_missing(missing: &[String]) {
    if !missing.is_empty() {
        println!("\nNot included:");
        for item in missing {
            println!("  {}", visible(item));
        }
    }
}

/// Puts the briefing where the agent can read it, in a folder that Git ignores.
fn write_briefing(package: &Path, restored: &RestoreSummary, missing: &[String]) -> Result<()> {
    let folder = restored.worktree.join(BRIEFING_FOLDER);
    // Fails if the repository has something there, such as a link to another place.
    std::fs::create_dir(&folder)?;
    std::fs::write(folder.join(".gitignore"), "*\n")?;
    let source = package.parent().unwrap_or(Path::new("."));
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        if entry.path() != package {
            std::fs::copy(entry.path(), folder.join(entry.file_name()))?;
        }
    }
    if let Some(transcript) = &restored.transcript {
        std::fs::copy(transcript, folder.join("conversation.jsonl"))?;
        std::fs::remove_file(transcript)?;
    }
    if !missing.is_empty() {
        let path = folder.join(BRIEFING);
        let mut text = std::fs::read_to_string(&path)?;
        text.push_str("\nNot included in this folder:\n\n");
        for item in missing {
            text.push_str(&format!("> {}\n", visible(item)));
        }
        std::fs::write(path, text)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_core::{MachineId, Repo, RepoId, SessionId, ThreadState, Tool, WorktreeId};

    fn tree(id: u128, repo: u128, path: Option<&Path>) -> Worktree {
        Worktree {
            id: WorktreeId::from_u128(id),
            machine: MachineId::from_u128(id),
            repo: Repo {
                id: RepoId::from_u128(repo),
                name: "app".into(),
                remote: None,
                root_commit: None,
            },
            path: path.map(Path::to_owned),
            branch: None,
            head: None,
        }
    }

    #[test]
    fn a_clone_is_found_by_project_and_not_by_folder() {
        let temp = tempfile::tempdir().unwrap();
        let thread = Thread {
            id: SessionId::from_u128(1),
            machine: MachineId::from_u128(1),
            tool: Tool::Codex,
            agent: None,
            native_id: "n".into(),
            is_subagent: false,
            title: "t".into(),
            state: ThreadState::Idle,
            cwd: None,
            worktrees: vec![WorktreeId::from_u128(1)],
            updated_at: chrono::Utc::now(),
        };
        let theirs = tree(1, 5, None);
        let other_project = tree(2, 6, Some(temp.path()));
        assert!(clones(&thread, &[theirs.clone(), other_project.clone()], None).is_err());
        let mine = tree(3, 5, Some(temp.path()));
        assert_eq!(
            clones(&thread, &[theirs, other_project, mine], None).unwrap(),
            [temp.path()]
        );
    }

    #[test]
    fn the_briefing_names_what_is_missing_and_stays_out_of_git() {
        let temp = tempfile::tempdir().unwrap();
        let (source, worktree) = (temp.path().join("fork"), temp.path().join("work"));
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&worktree).unwrap();
        let package = source.join("package.hlhandoff");
        std::fs::write(&package, "x").unwrap();
        std::fs::write(source.join(BRIEFING), "# Continue\n").unwrap();
        let restored = RestoreSummary {
            worktree: worktree.clone(),
            repository: temp.path().into(),
            branch: "b".into(),
            commit: "c".into(),
            transcript: None,
            warnings: Vec::new(),
        };
        write_briefing(&package, &restored, &["logo.png: binary".into()]).unwrap();
        let folder = worktree.join(BRIEFING_FOLDER);
        let text = std::fs::read_to_string(folder.join(BRIEFING)).unwrap();
        assert!(text.starts_with("# Continue\n") && text.contains("\n> logo.png: binary\n"));
        assert!(!folder.join("package.hlhandoff").exists());
        assert_eq!(
            std::fs::read_to_string(folder.join(".gitignore")).unwrap(),
            "*\n"
        );
        assert!(write_briefing(&package, &restored, &[]).is_err());
    }
}

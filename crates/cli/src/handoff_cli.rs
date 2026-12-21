// This module is compiled into both `hyperlattice` and the standalone
// `hl-handoff` binary; keep it free of interactive TUI dependencies.
use crate::paths::Paths;
use clap::Subcommand;
use eyre::{Context as _, Result, bail};
use hl_engine::handoff::{
    self, BundleMode, Commits, CreateOptions, CreateSummary, RestoreOptions, RestoreSummary,
    TranscriptInput,
};
use serde_json::json;
use std::fs::File;
use std::io::Write as _;
use std::path::PathBuf;

#[derive(Debug, Subcommand)]
pub enum HandoffCommand {
    #[command(about = "Create a portable session/workspace handoff package")]
    Create {
        #[arg(help = "Git worktree to snapshot")]
        workspace: PathBuf,
        #[arg(help = "Output .hlhandoff package")]
        output: PathBuf,
        #[arg(
            long,
            help = "Include complete git history instead of an incremental bundle"
        )]
        full_history: bool,
        #[arg(long, help = "Include ignored untracked files")]
        include_ignored: bool,
        #[arg(long, help = "Include a JSONL transcript file")]
        transcript: Option<PathBuf>,
        #[arg(long, help = "Transcript title stored in the manifest")]
        title: Option<String>,
        #[arg(long, help = "Provider slug associated with the transcript")]
        provider: Option<String>,
        #[arg(long, help = "Provider-native thread or checkpoint to resume")]
        native_id: Option<String>,
        #[arg(long, help = "Replace an existing output package")]
        force: bool,
        #[arg(long, help = "Print machine-readable JSON")]
        json: bool,
    },
    #[command(about = "Restore a handoff package into a fresh git worktree")]
    Restore {
        #[arg(help = "Input .hlhandoff package")]
        input: PathBuf,
        #[arg(help = "Fresh worktree directory to create")]
        target: PathBuf,
        #[arg(
            long,
            help = "Use an existing repository object store instead of the handoff cache"
        )]
        repo: Option<PathBuf>,
        #[arg(long, help = "Replace an existing target directory")]
        force: bool,
        #[arg(long, help = "Print machine-readable JSON")]
        json: bool,
    },
    #[command(about = "Read a handoff package from standard input and restore it")]
    Receive {
        #[arg(
            long,
            help = "Fresh worktree directory to create (defaults to Hyperlattice's handoff area)"
        )]
        target: Option<PathBuf>,
        #[arg(
            long,
            help = "Use an existing repository object store instead of the handoff cache"
        )]
        repo: Option<PathBuf>,
        #[arg(long, help = "Print machine-readable JSON")]
        json: bool,
        #[arg(
            long,
            hide = true,
            help = "Do not add the restored transcript to the session inbox"
        )]
        no_inbox: bool,
    },
    #[command(about = "Inspect a handoff package manifest and section sizes")]
    Inspect {
        #[arg(help = "Input .hlhandoff package")]
        input: PathBuf,
        #[arg(long, help = "Print machine-readable JSON")]
        json: bool,
    },
}

fn format_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn create_json(summary: &CreateSummary) -> serde_json::Value {
    json!({
        "output": summary.output,
        "package_bytes": summary.package_bytes,
        "manifest": summary.manifest,
        "sections": summary.sections,
    })
}

fn restore_json(summary: &RestoreSummary) -> serde_json::Value {
    json!({
        "worktree": summary.worktree,
        "repository": summary.repository,
        "branch": summary.branch,
        "commit": summary.commit,
        "transcript": summary.transcript,
        "warnings": summary.warnings,
    })
}

fn print_create(summary: &CreateSummary, json_output: bool) -> Result<()> {
    if json_output {
        println!("{}", serde_json::to_string(&create_json(summary))?);
    } else {
        let bundle = match summary.manifest.workspace.bundle {
            BundleMode::None => "shared commits only",
            BundleMode::Incremental => "incremental commits",
            BundleMode::Full => "full history",
        };
        println!(
            "created {} ({}, {}, {} commit {})",
            summary.output.display(),
            format_size(summary.package_bytes),
            bundle,
            summary
                .manifest
                .workspace
                .branch
                .as_deref()
                .unwrap_or("detached"),
            &summary.manifest.workspace.head[..12.min(summary.manifest.workspace.head.len())],
        );
        if let Some(session) = &summary.manifest.session {
            println!(
                "transcript: {} ({})",
                session.title,
                format_size(session.transcript_bytes)
            );
        }
        for warning in &summary.manifest.warnings {
            println!("warning: {warning}");
        }
    }
    Ok(())
}

fn print_restore(
    summary: &RestoreSummary,
    package: Option<&std::path::Path>,
    json_output: bool,
) -> Result<()> {
    if json_output {
        let mut value = restore_json(summary);
        if let Some(package) = package.filter(|path| path.exists()) {
            value["package"] = json!(package);
        }
        println!("{}", serde_json::to_string(&value)?);
    } else {
        println!(
            "restored {} on branch {} at {}",
            summary.worktree.display(),
            summary.branch,
            &summary.commit[..12.min(summary.commit.len())],
        );
        if let Some(transcript) = &summary.transcript {
            println!("transcript: {}", transcript.display());
        }
        if let Some(package) = package.filter(|path| path.exists()) {
            println!("package: {}", package.display());
        }
        for warning in &summary.warnings {
            println!("warning: {warning}");
        }
    }
    Ok(())
}

fn restore_options(
    paths: &Paths,
    target: PathBuf,
    repo: Option<PathBuf>,
    force: bool,
) -> RestoreOptions {
    RestoreOptions {
        target,
        repository: repo,
        cache_dir: paths.data.join("handoffs/repositories"),
        transcript_dir: paths.data.join("handoffs/transcripts"),
        force,
    }
}

fn owner_only(path: &std::path::Path) -> Result<()> {
    #[cfg(not(unix))]
    let _ = path;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

pub fn run(paths: &Paths, command: HandoffCommand) -> Result<()> {
    match command {
        HandoffCommand::Create {
            workspace,
            output,
            full_history,
            include_ignored,
            transcript,
            title,
            provider,
            native_id,
            force,
            json,
        } => {
            if output.exists() {
                if force {
                    std::fs::remove_file(&output)
                        .with_context(|| format!("could not replace {}", output.display()))?;
                } else {
                    bail!("handoff output already exists: {}", output.display());
                }
            }
            let mut transcript_file = transcript
                .as_ref()
                .map(File::open)
                .transpose()
                .with_context(|| "could not open the transcript file")?;
            let transcript = transcript_file.as_mut().map(|reader| TranscriptInput {
                provider: provider.clone(),
                native_id: native_id.clone(),
                title: title.clone().unwrap_or_else(|| {
                    transcript
                        .as_ref()
                        .and_then(|path| path.file_stem())
                        .map(|stem| stem.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "Handoff session".into())
                }),
                reader,
            });
            let summary = handoff::create(
                &workspace,
                &output,
                CreateOptions {
                    commits: if full_history {
                        Commits::All
                    } else {
                        Commits::Unpushed
                    },
                    include_ignored,
                    transcript,
                },
            )
            .map_err(eyre::Error::msg)?;
            owner_only(&output)?;
            print_create(&summary, json)
        }
        HandoffCommand::Restore {
            input,
            target,
            repo,
            force,
            json,
        } => {
            let options = restore_options(paths, target, repo, force);
            let summary = handoff::restore(&input, &options).map_err(eyre::Error::msg)?;
            print_restore(&summary, None, json)
        }
        HandoffCommand::Receive {
            target,
            repo,
            json,
            no_inbox,
        } => {
            let incoming = paths.data.join("handoffs/incoming");
            std::fs::create_dir_all(&incoming)?;
            let temporary = incoming.join(format!("{}.hlhandoff", uuid::Uuid::new_v4()));
            {
                let stdin = std::io::stdin();
                let mut input = stdin.lock();
                let mut output = File::create(&temporary)?;
                handoff::copy_stream(&mut input, &mut output)?;
                output.flush()?;
            }
            owner_only(&temporary)?;
            let (manifest, _) = handoff::inspect(&temporary).map_err(eyre::Error::msg)?;
            let package = incoming.join(format!("{}.hlhandoff", manifest.id));
            if package != temporary {
                std::fs::rename(&temporary, &package)?;
            }
            let target =
                target.unwrap_or_else(|| paths.data.join("handoffs/worktrees").join(&manifest.id));
            let options = restore_options(paths, target, repo, false);
            let summary = handoff::restore(&package, &options).map_err(eyre::Error::msg)?;
            if !no_inbox
                && let (Some(session), Some(transcript)) = (&manifest.session, &summary.transcript)
            {
                if manifest.id.len() > 128
                    || !manifest.id.chars().all(|character| {
                        character.is_ascii_alphanumeric() || matches!(character, '-' | '_')
                    })
                {
                    bail!("handoff manifest contains an unsafe id");
                }
                let record = handoff::HandoffInboxRecord {
                    version: 1,
                    id: manifest.id.clone(),
                    title: session.title.clone(),
                    provider: session.provider.clone(),
                    native_id: session.native_id.clone(),
                    worktree: summary.worktree.clone(),
                    transcript: transcript.clone(),
                    received_at: chrono::Utc::now(),
                    archived: false,
                    deleted: false,
                };
                handoff::write_inbox_record(&paths.data.join("handoffs/inbox"), &record)
                    .map_err(eyre::Error::msg)?;
            }
            let _ = std::fs::remove_file(&package);
            print_restore(&summary, Some(&package), json)
        }
        HandoffCommand::Inspect { input, json } => {
            let (manifest, sections) = handoff::inspect(&input).map_err(eyre::Error::msg)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string(&json!({
                        "manifest": manifest,
                        "sections": sections,
                    }))?
                );
            } else {
                println!("id: {}", manifest.id);
                println!("created: {}", manifest.created_at.to_rfc3339());
                println!("source: {}", manifest.workspace.source_root.display());
                println!(
                    "branch: {} ({})",
                    manifest.workspace.branch.as_deref().unwrap_or("detached"),
                    manifest.workspace.head
                );
                println!("bundle: {:?}", manifest.workspace.bundle);
                if let Some(session) = &manifest.session {
                    println!(
                        "transcript: {} ({})",
                        session.title,
                        format_size(session.transcript_bytes)
                    );
                }
                for section in sections {
                    println!(
                        "section: {} {} -> {}{}",
                        section.name,
                        format_size(section.uncompressed_len),
                        format_size(section.compressed_len),
                        if section.compressed {
                            " (compressed)"
                        } else {
                            ""
                        },
                    );
                }
                for warning in &manifest.warnings {
                    println!("warning: {warning}");
                }
            }
            Ok(())
        }
    }
}

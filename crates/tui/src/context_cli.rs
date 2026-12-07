use chrono::Utc;
use clap::{Subcommand, ValueEnum};
use eyre::{Result, bail, eyre};
use hl_core::{
    ContextScope, HandoffRecord, OrchestrationRunId, OwnershipRecord, ProjectId,
    VerificationStatus, WorkerId, WorkerLabel,
};
use hl_engine::context::{ContextStore, OwnershipEditOverlap, update_json};
use std::borrow::Cow;
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, clap::Args)]
pub struct ContextScopeArgs {
    #[arg(
        long,
        help = "Orchestration run UUID (defaults to HYPERLATTICE_RUN_ID)"
    )]
    run: Option<String>,
    #[arg(
        long,
        conflicts_with = "run",
        help = "Project UUID or project directory for project-scoped context"
    )]
    project: Option<String>,
}

impl ContextScopeArgs {
    fn resolve(&self) -> Result<ContextScope> {
        if let Some(project) = &self.project {
            let project = project.trim();
            if project.is_empty() {
                bail!("--project cannot be empty");
            }
            if let Ok(id) = project.parse::<ProjectId>() {
                return Ok(ContextScope::Project(id));
            }
            let path = PathBuf::from(project);
            if path.is_dir() {
                let path = std::path::absolute(path)
                    .map_err(|error| eyre!("cannot resolve project directory: {error}"))?;
                return Ok(ContextScope::Project(hl_engine::history::project_id(&path)));
            }
            bail!("--project must be a project UUID or an existing directory");
        }
        let run = self
            .run
            .clone()
            .or_else(|| std::env::var("HYPERLATTICE_RUN_ID").ok())
            .ok_or_else(|| eyre!("pass --run or set HYPERLATTICE_RUN_ID"))?;
        let run = run
            .trim()
            .strip_prefix("run:")
            .unwrap_or(run.trim())
            .to_owned();
        if run.is_empty() {
            bail!("run id cannot be empty");
        }
        let run = run
            .parse::<OrchestrationRunId>()
            .map_err(|error| eyre!("invalid run id: {error}"))?;
        Ok(ContextScope::Run(run))
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum CliVerificationStatus {
    Ok,
    Blocked,
    Failed,
}

impl From<CliVerificationStatus> for VerificationStatus {
    fn from(value: CliVerificationStatus) -> Self {
        match value {
            CliVerificationStatus::Ok => Self::Ok,
            CliVerificationStatus::Blocked => Self::Blocked,
            CliVerificationStatus::Failed => Self::Failed,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum ContextCommand {
    #[command(about = "Print or update the shared run brief")]
    Brief {
        #[command(flatten)]
        scope: ContextScopeArgs,
        #[arg(long, help = "Set the run goal/brief text")]
        set: Option<String>,
        #[arg(
            long = "constraint",
            help = "Constraint to include when setting the brief"
        )]
        constraints: Vec<String>,
        #[arg(
            long = "verify",
            help = "Verification command to include when setting the brief"
        )]
        verification: Vec<String>,
        #[arg(long, help = "Print machine-readable JSON")]
        json: bool,
    },
    #[command(about = "Set a shared context key")]
    Set {
        key: String,
        value: String,
        #[command(flatten)]
        scope: ContextScopeArgs,
        #[arg(
            long,
            help = "Author worker label (defaults to HYPERLATTICE_WORKER_LABEL)"
        )]
        worker: Option<String>,
        #[arg(
            long,
            help = "Canonical worker UUID (defaults to HYPERLATTICE_WORKER_ID)"
        )]
        worker_id: Option<String>,
        #[arg(long, help = "Print machine-readable JSON")]
        json: bool,
    },
    #[command(about = "Get a shared context key")]
    Get {
        key: String,
        #[command(flatten)]
        scope: ContextScopeArgs,
        #[arg(long, help = "Print machine-readable JSON")]
        json: bool,
    },
    #[command(about = "List shared context keys")]
    List {
        #[command(flatten)]
        scope: ContextScopeArgs,
        #[arg(long, help = "Print newline-delimited JSON")]
        json: bool,
        #[arg(
            long,
            requires = "json",
            help = "Stream complete entry values instead of bounded previews"
        )]
        full: bool,
    },
    #[command(about = "Publish a structured worker handoff")]
    Handoff {
        #[command(flatten)]
        scope: ContextScopeArgs,
        #[arg(long)]
        summary: String,
        #[arg(long = "files", help = "Changed file path; repeat for multiple files")]
        files: Vec<PathBuf>,
        #[arg(long)]
        branch: Option<String>,
        #[arg(long, value_enum, default_value_t = CliVerificationStatus::Ok)]
        status: CliVerificationStatus,
        #[arg(
            long = "question",
            help = "Open question; repeat for multiple questions"
        )]
        questions: Vec<String>,
        #[arg(
            long,
            help = "Author worker label (defaults to HYPERLATTICE_WORKER_LABEL)"
        )]
        worker: Option<String>,
        #[arg(
            long,
            help = "Canonical worker UUID (defaults to HYPERLATTICE_WORKER_ID)"
        )]
        worker_id: Option<String>,
        #[arg(long, help = "Print machine-readable JSON")]
        json: bool,
    },
    #[command(about = "List structured worker handoffs")]
    Handoffs {
        #[command(flatten)]
        scope: ContextScopeArgs,
        #[arg(long, help = "Print newline-delimited JSON")]
        json: bool,
        #[arg(
            long,
            help = "Stream complete handoff payloads instead of bounded previews"
        )]
        full: bool,
        #[arg(long, default_value_t = 100, help = "Maximum handoffs to print")]
        limit: usize,
    },
    #[command(about = "Claim ownership of path globs for a worker")]
    Own {
        #[command(flatten)]
        scope: ContextScopeArgs,
        #[arg(long = "glob", help = "Owned path glob; repeat for multiple globs")]
        globs: Vec<String>,
        #[arg(long)]
        worktree: Option<PathBuf>,
        #[arg(long)]
        branch: Option<String>,
        #[arg(long, help = "Worker label (defaults to HYPERLATTICE_WORKER_LABEL)")]
        worker: Option<String>,
        #[arg(
            long,
            help = "Canonical worker UUID (defaults to HYPERLATTICE_WORKER_ID)"
        )]
        worker_id: Option<String>,
        #[arg(long, help = "Print machine-readable JSON")]
        json: bool,
    },
    #[command(about = "Check whether path globs overlap existing ownership")]
    Overlaps {
        #[command(flatten)]
        scope: ContextScopeArgs,
        #[arg(long = "glob", help = "Path glob to check; repeat for multiple globs")]
        globs: Vec<String>,
        #[arg(long, help = "Exclude this worker label's existing claims")]
        worker: Option<String>,
        #[arg(long, help = "Canonical worker UUID to exclude")]
        worker_id: Option<String>,
        #[arg(long, help = "Print newline-delimited JSON")]
        json: bool,
    },
    #[command(about = "Check whether changed files overlap existing ownership")]
    CheckEdits {
        #[command(flatten)]
        scope: ContextScopeArgs,
        #[arg(long = "file", help = "Changed file path; repeat for multiple files")]
        files: Vec<PathBuf>,
        #[arg(long, help = "Worktree root used to relativize absolute changed files")]
        worktree: Option<PathBuf>,
        #[arg(long, help = "Exclude this worker label's existing claims")]
        worker: Option<String>,
        #[arg(long, help = "Canonical worker UUID to exclude")]
        worker_id: Option<String>,
        #[arg(long, help = "Print newline-delimited JSON")]
        json: bool,
        #[arg(long, help = "Exit nonzero when any overlap is found")]
        fail: bool,
    },
    #[command(about = "List worker ownership records")]
    Ownership {
        #[command(flatten)]
        scope: ContextScopeArgs,
        #[arg(long, help = "Print newline-delimited JSON")]
        json: bool,
    },
    #[command(about = "Watch shared context updates")]
    Watch {
        #[command(flatten)]
        scope: ContextScopeArgs,
        #[arg(long, help = "Print newline-delimited JSON")]
        json: bool,
        #[arg(long, help = "Start after this update sequence")]
        after: Option<u64>,
        #[arg(long, help = "Exit after printing currently available updates")]
        once: bool,
        #[arg(long, default_value_t = 250, help = "Polling interval in milliseconds")]
        interval_ms: u64,
    },
    #[command(about = "Render the bounded worker preamble")]
    Preamble {
        #[command(flatten)]
        scope: ContextScopeArgs,
        #[arg(long, default_value_t = 4096, help = "Maximum preamble size in bytes")]
        max_bytes: usize,
    },
}

fn context_worker(
    explicit_label: Option<String>,
    explicit_id: Option<String>,
) -> Result<(WorkerLabel, WorkerId)> {
    let explicit_id = explicit_id
        .map(|worker| {
            worker
                .parse::<WorkerId>()
                .map_err(|error| eyre!("invalid worker id: {error}"))
        })
        .transpose()?;
    let env_id = if explicit_id.is_some() {
        None
    } else {
        std::env::var("HYPERLATTICE_WORKER_ID")
            .ok()
            .filter(|worker| !worker.trim().is_empty())
            .map(|worker| {
                worker
                    .parse::<WorkerId>()
                    .map_err(|error| eyre!("invalid HYPERLATTICE_WORKER_ID: {error}"))
            })
            .transpose()?
    };
    if explicit_label
        .as_deref()
        .is_some_and(|worker| worker.trim().is_empty())
    {
        bail!("worker label cannot be empty");
    }
    let label = explicit_label
        .or_else(|| std::env::var("HYPERLATTICE_WORKER_LABEL").ok())
        .filter(|worker| !worker.trim().is_empty())
        .or_else(|| explicit_id.or(env_id).map(|worker| worker.to_string()))
        .unwrap_or_else(|| format!("cli-{}", std::process::id()));
    if label.trim().is_empty() {
        bail!("worker label cannot be empty");
    }
    let label = WorkerLabel::new(label);
    let worker_id = explicit_id.or(env_id).ok_or_else(|| {
        eyre!("pass --worker-id or set HYPERLATTICE_WORKER_ID for worker-authored writes")
    })?;
    Ok((label, worker_id))
}

fn resolve_overlap_exclusion(
    store: &ContextStore,
    scope: ContextScope,
    worker: Option<String>,
    worker_id: Option<String>,
) -> Result<Option<WorkerId>> {
    if worker
        .as_deref()
        .is_some_and(|worker| worker.trim().is_empty())
    {
        bail!("worker label cannot be empty");
    }
    if let Some(worker_id) = worker_id {
        return worker_id
            .parse::<WorkerId>()
            .map(Some)
            .map_err(|error| eyre!("invalid worker id: {error}"));
    }
    if let Some(label) = worker {
        let matches = store
            .ownership_workers_for_label(scope, &WorkerLabel::new(label))
            .map_err(|error| eyre!("{error}"))?;
        if matches.len() > 1 {
            bail!("worker label is ambiguous; pass --worker-id");
        }
        return Ok(matches.first().copied());
    }
    if let Ok(worker_id) = std::env::var("HYPERLATTICE_WORKER_ID")
        && !worker_id.trim().is_empty()
    {
        return worker_id
            .parse::<WorkerId>()
            .map(Some)
            .map_err(|error| eyre!("invalid HYPERLATTICE_WORKER_ID: {error}"));
    }
    Ok(None)
}

fn terminal_safe(value: &str) -> Cow<'_, str> {
    fn has_unsafe_control(value: &str) -> bool {
        let mut characters = value.chars().peekable();
        while let Some(character) = characters.next() {
            if character == '\r' {
                if characters.peek() != Some(&'\n') {
                    return true;
                }
            } else if character != '\n' && character != '\t' && character.is_control() {
                return true;
            }
        }
        false
    }

    if !has_unsafe_control(value) {
        return Cow::Borrowed(value);
    }
    let mut sanitized = String::with_capacity(value.len());
    let mut characters = value.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\r' && characters.peek() == Some(&'\n') {
            sanitized.push('\r');
        } else if character == '\n' || character == '\t' || !character.is_control() {
            sanitized.push(character);
        } else {
            sanitized.push('\u{fffd}');
        }
    }
    Cow::Owned(sanitized)
}

fn truncate_bytes(value: &str, max_bytes: usize) -> &str {
    if value.len() <= max_bytes {
        return value;
    }
    let mut end = max_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

fn verification_status_name(status: VerificationStatus) -> &'static str {
    match status {
        VerificationStatus::Unknown => "unknown",
        VerificationStatus::Ok => "ok",
        VerificationStatus::Blocked => "blocked",
        VerificationStatus::Failed => "failed",
    }
}

fn print_json_line(value: &impl serde::Serialize) -> Result<()> {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    serde_json::to_writer(&mut out, value)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

pub fn run(data_dir: PathBuf, command: ContextCommand) -> Result<()> {
    let mut store = ContextStore::open(&data_dir).map_err(|error| eyre!("{error}"))?;
    match command {
        ContextCommand::Brief {
            scope,
            set,
            constraints,
            verification,
            json,
        } => {
            let scope = scope.resolve()?;
            if let Some(goal) = set {
                if goal.trim().is_empty() {
                    bail!("--set cannot be empty");
                }
                let constraints = (!constraints.is_empty()).then_some(constraints.as_slice());
                let verification = (!verification.is_empty()).then_some(verification.as_slice());
                let brief = store
                    .merge_brief(scope, &goal, constraints, verification)
                    .map_err(|error| eyre!("{error}"))?;
                if json {
                    print_json_line(&brief)?;
                } else {
                    println!("Updated shared brief");
                }
                return Ok(());
            }
            let brief = store
                .brief(scope)
                .map_err(|error| eyre!("{error}"))?
                .ok_or_else(|| eyre!("no shared brief exists for {scope}"))?;
            if json {
                print_json_line(&brief)?;
            } else {
                println!("{}", terminal_safe(&brief.goal));
                if !brief.constraints.is_empty() {
                    println!("Constraints:");
                    for constraint in brief.constraints {
                        println!("- {}", terminal_safe(&constraint));
                    }
                }
                if !brief.verification_commands.is_empty() {
                    println!("Verification:");
                    for command in brief.verification_commands {
                        println!("- {}", terminal_safe(&command));
                    }
                }
            }
        }
        ContextCommand::Set {
            key,
            value,
            scope,
            worker,
            worker_id,
            json,
        } => {
            let scope = scope.resolve()?;
            let (_label, worker_id) = context_worker(worker, worker_id)?;
            let entry = store
                .set_entry(scope, &key, &value, Some(&worker_id))
                .map_err(|error| eyre!("{error}"))?;
            if json {
                print_json_line(&entry)?;
            } else {
                println!("Set {} (v{})", entry.key, entry.version);
            }
        }
        ContextCommand::Get { key, scope, json } => {
            let scope = scope.resolve()?;
            let entry = store
                .entry(scope, &key)
                .map_err(|error| eyre!("{error}"))?
                .ok_or_else(|| eyre!("no context entry named {key}"))?;
            if json {
                print_json_line(&entry)?;
            } else {
                println!("{}", terminal_safe(&entry.value));
            }
        }
        ContextCommand::List { scope, json, full } => {
            let scope = scope.resolve()?;
            if json {
                let written = if full {
                    store
                        .fold_entries(scope, Ok(()), |result: std::io::Result<()>, entry| {
                            result.and_then(|()| {
                                let stdout = std::io::stdout();
                                let mut out = stdout.lock();
                                serde_json::to_writer(&mut out, &entry)
                                    .map_err(std::io::Error::other)?;
                                out.write_all(b"\n")?;
                                out.flush()
                            })
                        })
                        .map_err(|error| eyre!("{error}"))?
                } else {
                    store
                        .fold_entry_previews(scope, Ok(()), |result: std::io::Result<()>, entry| {
                            result.and_then(|()| {
                                let stdout = std::io::stdout();
                                let mut out = stdout.lock();
                                serde_json::to_writer(&mut out, &entry)
                                    .map_err(std::io::Error::other)?;
                                out.write_all(b"\n")?;
                                out.flush()
                            })
                        })
                        .map_err(|error| eyre!("{error}"))?
                };
                written?;
            } else {
                let written = store
                    .fold_entry_keys(
                        scope,
                        Ok(()),
                        |result: std::io::Result<()>, key, version| {
                            result.and_then(|()| {
                                writeln!(std::io::stdout().lock(), "{key}\tv{version}")
                            })
                        },
                    )
                    .map_err(|error| eyre!("{error}"))?;
                written?;
            }
        }
        ContextCommand::Handoff {
            scope,
            summary,
            files,
            branch,
            status,
            questions,
            worker,
            worker_id,
            json,
        } => {
            let scope = scope.resolve()?;
            let (label, worker_id) = context_worker(worker, worker_id)?;
            let handoff = HandoffRecord {
                worker: worker_id,
                summary: summary.into(),
                changed_files: files,
                branch: branch.map(Into::into),
                verification_status: status.into(),
                open_questions: questions.into_iter().map(Into::into).collect(),
                updated_at: Utc::now(),
            };
            let overlaps = store
                .record_handoff_with_overlaps(scope, &handoff, &label)
                .map_err(|error| eyre!("{error}"))?;
            if json {
                print_json_line(&serde_json::json!({
                    "handoff": handoff,
                    "overlaps": overlaps,
                }))?;
            } else {
                println!("Recorded handoff for {}", terminal_safe(&label.to_string()));
                for overlap in &overlaps {
                    eprintln!(
                        "warning: {} overlaps {} owned by {}",
                        terminal_safe(&overlap.changed_file),
                        terminal_safe(&overlap.owned_glob),
                        terminal_safe(&overlap.label.to_string())
                    );
                }
            }
        }
        ContextCommand::Own {
            scope,
            globs,
            worktree,
            branch,
            worker,
            worker_id,
            json,
        } => {
            let scope = scope.resolve()?;
            if globs.is_empty() {
                bail!("pass at least one --glob");
            }
            let (label, worker_id) = context_worker(worker, worker_id)?;
            let worktree = match worktree {
                Some(worktree) if worktree.is_absolute() => worktree,
                Some(worktree) => std::env::current_dir()
                    .map_err(|error| eyre!("cannot resolve current worktree: {error}"))?
                    .join(worktree),
                None => std::env::current_dir()
                    .map_err(|error| eyre!("cannot resolve current worktree: {error}"))?,
            };
            let worktree = hl_engine::context::canonicalize_worktree_path(&worktree);
            let ownership = OwnershipRecord {
                worker: worker_id,
                label: label.clone(),
                worktree,
                branch: branch.map(Into::into),
                globs: globs.into_iter().map(Into::into).collect(),
            };
            if json {
                let overlaps = store
                    .claim_ownership(scope, &ownership)
                    .map_err(|error| eyre!("{error}"))?;
                print_json_line(&serde_json::json!({
                    "ownership": ownership,
                    "overlaps": overlaps,
                }))?;
            } else {
                let written = store
                    .claim_ownership_with_overlap_fold(
                        scope,
                        &ownership,
                        Ok(()),
                        |result: std::io::Result<()>, overlap| {
                            result.and_then(|()| {
                                writeln!(
                                    std::io::stderr().lock(),
                                    "warning: {} may overlap {} owned by {}",
                                    terminal_safe(&overlap.requested_glob),
                                    terminal_safe(&overlap.owned_glob),
                                    terminal_safe(&overlap.label.to_string())
                                )
                            })
                        },
                    )
                    .map_err(|error| eyre!("{error}"))?;
                written?;
                println!(
                    "Recorded ownership for {}",
                    terminal_safe(&label.to_string())
                );
            }
        }
        ContextCommand::Overlaps {
            scope,
            globs,
            worker,
            worker_id,
            json,
        } => {
            let scope = scope.resolve()?;
            if globs.is_empty() {
                bail!("pass at least one --glob");
            }
            let exclude_worker = resolve_overlap_exclusion(&store, scope, worker, worker_id)?;
            let written = store
                .fold_ownership_overlaps(
                    scope,
                    &globs,
                    exclude_worker.as_ref(),
                    Ok(()),
                    |result: std::io::Result<()>, overlap| {
                        result.and_then(|()| {
                            if json {
                                let stdout = std::io::stdout();
                                let mut out = stdout.lock();
                                serde_json::to_writer(&mut out, &overlap)
                                    .map_err(std::io::Error::other)?;
                                out.write_all(b"\n")?;
                                out.flush()
                            } else {
                                println!(
                                    "{}\t{}\t{}",
                                    terminal_safe(&overlap.label.to_string()),
                                    terminal_safe(&overlap.owned_glob),
                                    terminal_safe(&overlap.requested_glob)
                                );
                                Ok(())
                            }
                        })
                    },
                )
                .map_err(|error| eyre!("{error}"))?;
            written?;
        }
        ContextCommand::CheckEdits {
            scope,
            files,
            worktree,
            worker,
            worker_id,
            json,
            fail,
        } => {
            let scope = scope.resolve()?;
            if files.is_empty() {
                bail!("pass at least one --file");
            }
            let exclude_worker = resolve_overlap_exclusion(&store, scope, worker, worker_id)?;
            let worktree = worktree
                .map(|worktree| {
                    let worktree = if worktree.is_absolute() {
                        worktree
                    } else {
                        std::env::current_dir()?.join(worktree)
                    };
                    Ok::<PathBuf, std::io::Error>(hl_engine::context::canonicalize_worktree_path(
                        &worktree,
                    ))
                })
                .transpose()
                .map_err(|error| eyre!("cannot resolve check-edits worktree: {error}"))?;
            let mut found = false;
            let mut write_overlap = |result: std::io::Result<()>, overlap: OwnershipEditOverlap| {
                found = true;
                result.and_then(|()| {
                    if json {
                        let stdout = std::io::stdout();
                        let mut out = stdout.lock();
                        serde_json::to_writer(&mut out, &overlap).map_err(std::io::Error::other)?;
                        out.write_all(b"\n")?;
                        out.flush()
                    } else {
                        println!(
                            "{}\t{}\t{}",
                            terminal_safe(&overlap.label.to_string()),
                            terminal_safe(&overlap.owned_glob),
                            terminal_safe(&overlap.changed_file)
                        );
                        Ok(())
                    }
                })
            };
            let written = if let Some(worktree) = worktree.as_deref() {
                store
                    .fold_ownership_edit_overlaps_with_worktree(
                        scope,
                        &files,
                        worktree,
                        exclude_worker.as_ref(),
                        Ok(()),
                        &mut write_overlap,
                    )
                    .map_err(|error| eyre!("{error}"))?
            } else {
                store
                    .fold_ownership_edit_overlaps(
                        scope,
                        &files,
                        exclude_worker.as_ref(),
                        Ok(()),
                        &mut write_overlap,
                    )
                    .map_err(|error| eyre!("{error}"))?
            };
            written?;
            if fail && found {
                bail!("changed files overlap existing ownership");
            }
        }
        ContextCommand::Ownership { scope, json } => {
            let scope = scope.resolve()?;
            let written = store
                .fold_ownership(scope, Ok(()), |result: std::io::Result<()>, ownership| {
                    result.and_then(|()| {
                        let stdout = std::io::stdout();
                        let mut out = stdout.lock();
                        if json {
                            serde_json::to_writer(&mut out, &ownership)
                                .map_err(std::io::Error::other)?;
                            out.write_all(b"\n")?;
                            out.flush()
                        } else {
                            write!(
                                out,
                                "{}\t{}\t",
                                terminal_safe(&ownership.label.to_string()),
                                terminal_safe(ownership.branch.as_deref().unwrap_or("-"))
                            )?;
                            for (index, glob) in ownership.globs.iter().enumerate() {
                                if index > 0 {
                                    out.write_all(b",")?;
                                }
                                write!(out, "{}", terminal_safe(glob))?;
                            }
                            writeln!(out)
                        }
                    })
                })
                .map_err(|error| eyre!("{error}"))?;
            written?;
        }
        ContextCommand::Handoffs {
            scope,
            json,
            full,
            limit,
        } => {
            let scope = scope.resolve()?;
            if limit == 0 {
                bail!("--limit must be at least 1");
            }
            if full {
                let written = store
                    .fold_handoffs(
                        scope,
                        limit,
                        Ok(()),
                        |result: std::io::Result<()>, handoff| {
                            result.and_then(|()| {
                                let stdout = std::io::stdout();
                                let mut out = stdout.lock();
                                if json {
                                    serde_json::to_writer(&mut out, &handoff)
                                        .map_err(std::io::Error::other)?;
                                    out.write_all(b"\n")?;
                                    out.flush()
                                } else {
                                    writeln!(
                                        out,
                                        "{}\t{}\t{}",
                                        terminal_safe(&handoff.worker.to_string()),
                                        verification_status_name(handoff.verification_status),
                                        terminal_safe(&handoff.summary)
                                    )
                                }
                            })
                        },
                    )
                    .map_err(|error| eyre!("{error}"))?;
                written?;
            } else {
                let stdout = std::io::stdout();
                let mut out = stdout.lock();
                for handoff in store
                    .handoff_previews(scope, limit)
                    .map_err(|error| eyre!("{error}"))?
                {
                    if json {
                        serde_json::to_writer(&mut out, &handoff)?;
                        out.write_all(b"\n")?;
                    } else {
                        writeln!(
                            out,
                            "{}\t{}\t{}\t{}",
                            terminal_safe(&handoff.label.to_string()),
                            verification_status_name(handoff.verification_status),
                            terminal_safe(&handoff.summary_preview),
                            handoff.updated_at.to_rfc3339()
                        )?;
                    }
                }
                out.flush()?;
            }
        }
        ContextCommand::Watch {
            scope,
            json,
            after,
            once,
            interval_ms,
        } => {
            let scope = scope.resolve()?;
            let mut sequence = match after {
                Some(after) => after,
                None => store
                    .latest_sequence(scope)
                    .map_err(|error| eyre!("{error}"))?,
            };
            const WATCH_BATCH_SIZE: usize = 100;
            loop {
                let updates = store
                    .updates_since(scope, sequence, WATCH_BATCH_SIZE)
                    .map_err(|error| eyre!("{error}"))?;
                let page_len = updates.len();
                for update in updates {
                    sequence = sequence.max(update.sequence);
                    if json {
                        print_json_line(&update_json(&update))?;
                    } else {
                        println!(
                            "{}\t{:?}\t{}\t{}",
                            update.sequence,
                            update.kind,
                            update.subject.as_deref().unwrap_or("-"),
                            update
                                .worker
                                .as_ref()
                                .map(ToString::to_string)
                                .map(|worker| terminal_safe(&worker).into_owned())
                                .unwrap_or_else(|| "-".into())
                        );
                    }
                }
                if once {
                    if page_len < WATCH_BATCH_SIZE {
                        break;
                    }
                    continue;
                }
                std::thread::sleep(Duration::from_millis(interval_ms.max(10)));
            }
        }
        ContextCommand::Preamble { scope, max_bytes } => {
            let scope = scope.resolve()?;
            if max_bytes == 0 {
                bail!("--max-bytes must be at least 1");
            }
            let preamble = store
                .render_preamble(scope, max_bytes)
                .map_err(|error| eyre!("{error}"))?;
            print!("{}", truncate_bytes(&terminal_safe(&preamble), max_bytes));
        }
    }
    Ok(())
}

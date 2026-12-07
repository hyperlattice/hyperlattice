use chrono::Utc;
use clap::{Args, Subcommand, ValueEnum};
use eyre::{Result, eyre};
use hl_core::{
    ContextUpdate, HandoffRecord, OrchestrationRunId, OwnershipRecord, OwnershipSummary, ProjectId,
    VerificationStatus,
};
use hl_engine::context::{ContextStore, DEFAULT_PREAMBLE_BYTES, OwnershipPatch};
use serde::Serialize;
use serde_json::json;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Debug, Args)]
pub struct RunSelection {
    #[arg(long, help = "Orchestration run id (defaults to HYPERLATTICE_RUN_ID)")]
    run: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum ContextCommand {
    #[command(about = "Create an orchestration run context")]
    Init {
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        goal: Option<String>,
        #[arg(long, help = "Project id to scope this run to")]
        project: Option<String>,
        #[arg(long, help = "Print machine-readable JSON")]
        json: bool,
    },
    #[command(about = "Show or update the run brief")]
    Brief {
        #[command(flatten)]
        run: RunSelection,
        #[arg(long, help = "Set the run goal")]
        set: Option<String>,
        #[arg(long, help = "Set shared constraints")]
        constraints: Option<String>,
        #[arg(
            long = "verify",
            action = clap::ArgAction::Append,
            help = "Set a verification command; repeat for multiple commands"
        )]
        verify: Vec<String>,
        #[arg(long, help = "Print machine-readable JSON")]
        json: bool,
    },
    #[command(about = "Set a shared context key")]
    Set {
        key: String,
        value: String,
        #[command(flatten)]
        run: RunSelection,
        #[arg(
            long,
            help = "Author worker label (defaults to HYPERLATTICE_WORKER_ID)"
        )]
        worker: Option<String>,
        #[arg(long, help = "Print machine-readable JSON")]
        json: bool,
    },
    #[command(about = "Get a shared context key")]
    Get {
        key: String,
        #[command(flatten)]
        run: RunSelection,
        #[arg(long, help = "Print machine-readable JSON")]
        json: bool,
    },
    #[command(about = "List shared context keys")]
    List {
        #[command(flatten)]
        run: RunSelection,
        #[arg(long, help = "Only list keys with this prefix")]
        prefix: Option<String>,
        #[arg(long, help = "Start after this key for keyset pagination")]
        after: Option<String>,
        #[arg(long, help = "Maximum number of keys to print")]
        limit: Option<usize>,
        #[arg(long, help = "Print newline-delimited JSON")]
        json: bool,
    },
    #[command(about = "Record a structured worker handoff")]
    Handoff {
        #[command(flatten)]
        run: RunSelection,
        #[arg(
            long,
            help = "Write a handoff with this summary; omit to read handoffs"
        )]
        summary: Option<String>,
        #[arg(
            long = "file",
            visible_alias = "files",
            action = clap::ArgAction::Append,
            help = "Changed file; repeat for multiple files"
        )]
        files: Vec<String>,
        #[arg(long, value_enum)]
        status: Option<CliVerificationStatus>,
        #[arg(
            long,
            help = "Worker label (defaults to HYPERLATTICE_WORKER_ID or local)"
        )]
        worker: Option<String>,
        #[arg(long)]
        branch: Option<String>,
        #[arg(
            long = "question",
            action = clap::ArgAction::Append,
            help = "Open question; repeat for multiple questions"
        )]
        questions: Vec<String>,
        #[arg(long, help = "Print machine-readable JSON")]
        json: bool,
    },
    #[command(about = "Show or update worker ownership")]
    Ownership {
        #[command(flatten)]
        run: RunSelection,
        #[arg(
            long,
            help = "Worker label (defaults to HYPERLATTICE_WORKER_ID when reading)"
        )]
        worker: Option<String>,
        #[arg(
            long = "glob",
            action = clap::ArgAction::Append,
            help = "Owned glob; repeat for multiple globs"
        )]
        globs: Vec<String>,
        #[arg(long, help = "Worker worktree path")]
        worktree: Option<String>,
        #[arg(long)]
        branch: Option<String>,
        #[arg(
            long,
            conflicts_with = "worktree",
            help = "Clear the saved worktree path"
        )]
        clear_worktree: bool,
        #[arg(long, conflicts_with = "branch", help = "Clear the saved branch")]
        clear_branch: bool,
        #[arg(
            long,
            conflicts_with = "globs",
            help = "Clear all saved ownership globs"
        )]
        clear_globs: bool,
        #[arg(long, help = "Write ownership even when no other fields are supplied")]
        set: bool,
        #[arg(
            long,
            conflicts_with = "worker",
            help = "List all workers, ignoring HYPERLATTICE_WORKER_ID"
        )]
        all: bool,
        #[arg(
            long,
            requires = "all",
            help = "Start after this worker for pagination"
        )]
        after: Option<String>,
        #[arg(long, requires = "all", help = "Maximum number of workers to print")]
        limit: Option<usize>,
        #[arg(long, help = "Print machine-readable JSON")]
        json: bool,
    },
    #[command(about = "Watch shared context updates")]
    Watch {
        #[command(flatten)]
        run: RunSelection,
        #[arg(long, help = "Print newline-delimited JSON")]
        json: bool,
        #[arg(long, help = "Replay existing events instead of only new updates")]
        all: bool,
        #[arg(long, help = "Stop after this many seconds")]
        timeout: Option<u64>,
        #[arg(long, default_value_t = 250, help = "Polling interval in milliseconds")]
        interval_ms: u64,
    },
    #[command(about = "Render the bounded worker context preamble")]
    Preamble {
        #[command(flatten)]
        run: RunSelection,
        #[arg(long, help = "Worker label for ownership-specific context")]
        worker: Option<String>,
        #[arg(long, default_value_t = DEFAULT_PREAMBLE_BYTES)]
        max_bytes: usize,
        #[arg(long, help = "Print machine-readable JSON")]
        json: bool,
    },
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

pub fn run(data: PathBuf, command: ContextCommand) -> Result<()> {
    let mut store = ContextStore::open_data_dir(data)?;
    match command {
        ContextCommand::Init {
            name,
            goal,
            project,
            json,
        } => {
            let project = project
                .map(|project| {
                    project
                        .parse::<ProjectId>()
                        .map_err(|error| eyre!("invalid project id {project}: {error}"))
                })
                .transpose()?;
            let run = store.create_run(name.as_deref(), goal.as_deref(), project)?;
            if json {
                print_json(&json!({
                    "run": run,
                    "name": name.unwrap_or_default(),
                    "goal": goal.unwrap_or_default(),
                    "project": project,
                }))?;
            } else {
                println!("{run}");
            }
        }
        ContextCommand::Brief {
            run,
            set,
            constraints,
            verify,
            json,
        } => {
            let run = resolve_run(run.run.as_deref())?;
            let updating = set.is_some() || constraints.is_some() || !verify.is_empty();
            let brief = if updating {
                store
                    .update_brief(
                        run,
                        set.as_deref(),
                        constraints.as_deref(),
                        (!verify.is_empty()).then_some(verify.as_slice()),
                    )?
                    .0
            } else {
                store
                    .brief(run)?
                    .ok_or_else(|| eyre!("no orchestration run matches {run}"))?
            };
            if json {
                print_json(&json!({ "run": run, "brief": brief }))?;
            } else if !brief.goal.is_empty() {
                println!("{}", brief.goal);
            }
        }
        ContextCommand::Set {
            key,
            value,
            run,
            worker,
            json,
        } => {
            let run = resolve_run(run.run.as_deref())?;
            let worker = worker.or_else(worker_env);
            let (entry, update) = store.set_entry(run, &key, &value, worker.as_deref())?;
            if json {
                print_json(&json!({ "entry": entry, "update": update }))?;
            } else {
                println!("{}\tv{}", terminal_safe(&entry.key), entry.version);
            }
        }
        ContextCommand::Get { key, run, json } => {
            let run = resolve_run(run.run.as_deref())?;
            ensure_context_run(&store, run)?;
            let entry = store
                .entry(run, &key)?
                .ok_or_else(|| eyre!("no context key {key} in run {run}"))?;
            if json {
                print_json(&entry)?;
            } else {
                println!("{}", entry.value);
            }
        }
        ContextCommand::List {
            run,
            prefix,
            after,
            limit,
            json,
        } => {
            let run = resolve_run(run.run.as_deref())?;
            ensure_context_run(&store, run)?;
            if prefix.as_deref() == Some("") {
                return Err(eyre!("context list prefix cannot be empty"));
            }
            if after.as_deref() == Some("") {
                return Err(eyre!("context list cursor cannot be empty"));
            }
            let entries = if after.is_some() || limit.is_some() {
                store.entry_summaries_page(run, prefix.as_deref(), after.as_deref(), limit)?
            } else if let Some(prefix) = prefix {
                store.entry_summaries_with_prefix(run, &prefix)?
            } else {
                store.entry_summaries(run)?
            };
            for entry in entries {
                if json {
                    print_json(&entry)?;
                } else {
                    println!(
                        "{}\tv{}\t{}\t{}",
                        terminal_safe(&entry.key),
                        entry.version,
                        terminal_safe(entry.author_worker.as_deref().unwrap_or("-")),
                        entry.updated_at.to_rfc3339()
                    );
                }
            }
        }
        ContextCommand::Handoff {
            run,
            summary,
            files,
            status,
            worker,
            branch,
            questions,
            json,
        } => {
            let run = resolve_run(run.run.as_deref())?;
            let selected_worker = worker.or_else(worker_env);
            if let Some(summary) = summary {
                let worker = selected_worker.unwrap_or_else(|| "local".into());
                let handoff = HandoffRecord {
                    worker,
                    summary,
                    changed_files: files,
                    branch,
                    verification_status: status.unwrap_or(CliVerificationStatus::Ok).into(),
                    open_questions: questions,
                    updated_at: Utc::now(),
                };
                let update = store.record_handoff(run, &handoff)?;
                if json {
                    print_json(&json!({ "handoff": handoff, "update": update }))?;
                } else {
                    println!("handoff\t{}\t{}", handoff.worker, update.sequence);
                }
            } else {
                if !files.is_empty()
                    || status.is_some()
                    || branch.is_some()
                    || !questions.is_empty()
                {
                    return Err(eyre!(
                        "handoff write options require --summary; omit them to read handoffs"
                    ));
                }
                if let Some(worker) = selected_worker {
                    let handoff = store
                        .handoff(run, &worker)?
                        .ok_or_else(|| eyre!("no handoff for worker {worker} in run {run}"))?;
                    print_handoff(&handoff, json)?;
                } else {
                    let handoffs = store.handoffs(run)?;
                    if handoffs.is_empty() {
                        return Err(eyre!("no handoffs in run {run}"));
                    }
                    for handoff in handoffs {
                        print_handoff(&handoff, json)?;
                    }
                }
            }
        }
        ContextCommand::Ownership {
            run,
            worker,
            globs,
            worktree,
            branch,
            clear_worktree,
            clear_branch,
            clear_globs,
            set,
            all,
            after,
            limit,
            json,
        } => {
            let run = resolve_run(run.run.as_deref())?;
            ensure_context_run(&store, run)?;
            let writing = set
                || !globs.is_empty()
                || worktree.is_some()
                || branch.is_some()
                || clear_worktree
                || clear_branch
                || clear_globs;
            if after.as_deref() == Some("") {
                return Err(eyre!("ownership list cursor cannot be empty"));
            }
            let selected_worker = if all {
                None
            } else {
                worker.or_else(worker_env)
            };
            if writing {
                let worker = selected_worker
                    .ok_or_else(|| eyre!("pass --worker or set HYPERLATTICE_WORKER_ID"))?;
                let patch = OwnershipPatch {
                    worktree_path: if clear_worktree {
                        Some(None)
                    } else {
                        worktree.map(Some)
                    },
                    branch: if clear_branch {
                        Some(None)
                    } else {
                        branch.map(Some)
                    },
                    globs: if clear_globs {
                        Some(Vec::new())
                    } else if globs.is_empty() {
                        None
                    } else {
                        Some(globs)
                    },
                };
                let (ownership, update) = store.update_ownership(run, &worker, &patch)?;
                if json {
                    print_json(&json!({ "ownership": ownership, "update": update }))?;
                } else {
                    println!("ownership\t{}\t{}", ownership.worker, update.sequence);
                }
            } else if let Some(worker) = selected_worker {
                let ownership = store
                    .ownership_for_worker(run, &worker)?
                    .ok_or_else(|| eyre!("no ownership for worker {worker} in run {run}"))?;
                print_ownership(&ownership, json)?;
            } else {
                let ownership = store.ownership_summaries_page(run, after.as_deref(), limit)?;
                if ownership.is_empty() && after.is_none() && limit.is_none() {
                    return Err(eyre!("no ownership records in run {run}"));
                }
                for record in ownership {
                    print_ownership_summary(&record, json)?;
                }
            }
        }
        ContextCommand::Watch {
            run,
            json,
            all,
            timeout,
            interval_ms,
        } => {
            let run = resolve_run(run.run.as_deref())?;
            ensure_context_run(&store, run)?;
            let replay_target = if all {
                Some(store.latest_sequence(run)?)
            } else {
                None
            };
            let mut after = if all { 0 } else { store.latest_sequence(run)? };
            let started = Instant::now();
            let interval = Duration::from_millis(interval_ms.max(10));
            loop {
                let updates = store.events_after(run, after, 256)?;
                let full_batch = updates.len() == 256;
                for update in updates {
                    after = after.max(update.sequence);
                    print_update(&update, json)?;
                }
                let remaining = timeout
                    .map(|seconds| Duration::from_secs(seconds).saturating_sub(started.elapsed()));
                if replay_target.is_some_and(|target| after >= target) && timeout == Some(0) {
                    break;
                }
                if full_batch && timeout == Some(0) {
                    continue;
                }
                if remaining.is_some_and(|duration| duration.is_zero()) {
                    break;
                }
                if full_batch {
                    continue;
                }
                let sleep_for = remaining.map_or(interval, |remaining| interval.min(remaining));
                std::thread::sleep(sleep_for);
            }
        }
        ContextCommand::Preamble {
            run,
            worker,
            max_bytes,
            json,
        } => {
            let run = resolve_run(run.run.as_deref())?;
            let preamble = store.render_preamble(run, worker.as_deref(), max_bytes)?;
            if json {
                print_json(&json!({ "run": run, "preamble": preamble }))?;
            } else {
                println!("{preamble}");
            }
        }
    }
    Ok(())
}

fn print_ownership_summary(ownership: &OwnershipSummary, json: bool) -> Result<()> {
    if json {
        return print_json(ownership);
    }
    println!(
        "{}\t{}\t{}",
        terminal_safe(&ownership.worker),
        terminal_safe(ownership.worktree_path.as_deref().unwrap_or("-")),
        terminal_safe(ownership.branch.as_deref().unwrap_or("-"))
    );
    for glob in &ownership.globs_preview {
        println!("- {}", terminal_safe(glob));
    }
    Ok(())
}

fn print_ownership(ownership: &OwnershipRecord, json: bool) -> Result<()> {
    if json {
        return print_json(ownership);
    }
    println!(
        "{}\t{}\t{}",
        terminal_safe(&ownership.worker),
        terminal_safe(ownership.worktree_path.as_deref().unwrap_or("-")),
        terminal_safe(ownership.branch.as_deref().unwrap_or("-"))
    );
    for glob in &ownership.globs {
        println!("- {}", terminal_safe(glob));
    }
    Ok(())
}

fn print_handoff(handoff: &HandoffRecord, json: bool) -> Result<()> {
    if json {
        return print_json(handoff);
    }
    println!(
        "{}\t{}\t{}",
        terminal_safe(&handoff.worker),
        handoff.verification_status,
        terminal_safe(handoff.branch.as_deref().unwrap_or("-"))
    );
    println!("{}", terminal_safe(&handoff.summary));
    if !handoff.changed_files.is_empty() {
        println!("changed files:");
        for file in &handoff.changed_files {
            println!("- {}", terminal_safe(file));
        }
    }
    if !handoff.open_questions.is_empty() {
        println!("open questions:");
        for question in &handoff.open_questions {
            println!("- {}", terminal_safe(question));
        }
    }
    Ok(())
}

fn terminal_safe(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_control() {
                '\u{fffd}'
            } else {
                character
            }
        })
        .collect()
}

fn ensure_context_run(store: &ContextStore, run: OrchestrationRunId) -> Result<()> {
    if store.run(run)?.is_none() {
        return Err(eyre!("no orchestration run matches {run}"));
    }
    Ok(())
}

fn resolve_run(value: Option<&str>) -> Result<OrchestrationRunId> {
    let value = value
        .map(str::to_owned)
        .or_else(|| std::env::var("HYPERLATTICE_RUN_ID").ok())
        .ok_or_else(|| eyre!("pass --run or set HYPERLATTICE_RUN_ID"))?;
    value
        .parse()
        .map_err(|error| eyre!("invalid orchestration run id {value}: {error}"))
}

fn worker_env() -> Option<String> {
    std::env::var("HYPERLATTICE_WORKER_ID")
        .ok()
        .filter(|worker| !worker.trim().is_empty())
}

fn print_json(value: &impl Serialize) -> Result<()> {
    println!("{}", serde_json::to_string(value)?);
    Ok(())
}

fn print_update(update: &ContextUpdate, json: bool) -> Result<()> {
    if json {
        print_json(update)
    } else {
        println!(
            "{}\t{}\t{}\t{}",
            update.sequence,
            update.kind,
            update.subject.as_deref().unwrap_or("-"),
            update.worker.as_deref().unwrap_or("-")
        );
        Ok(())
    }
}

#![allow(unused_imports)]
use chrono::Utc;
use clap::{Subcommand, ValueEnum};
use eyre::{Result, bail, eyre};
use hl_core::{
    ContextScope, HandoffRecord, OrchestrationRunId, ProjectId, VerificationStatus, WorkerId,
    WorkerLabel,
};
use hl_engine::context::{ContextError, ContextStore, update_json};
use std::borrow::Cow;
use std::fmt;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::time::Duration;

mod commands;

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
    #[command(about = "Import newline-delimited JSON context entries")]
    Import {
        #[command(flatten)]
        scope: ContextScopeArgs,
        #[arg(long, help = "Read entries from this file instead of standard input")]
        file: Option<PathBuf>,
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

struct ImportEntry {
    key: String,
    value: String,
}

impl<'de> serde::Deserialize<'de> for ImportEntry {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct ImportEntryVisitor;

        impl<'de> serde::de::Visitor<'de> for ImportEntryVisitor {
            type Value = ImportEntry;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a context entry object")
            }

            fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut key = None;
                let mut value = None;
                while let Some(field) = map.next_key::<String>()? {
                    match field.as_str() {
                        "key" => {
                            if key.is_some() {
                                return Err(serde::de::Error::duplicate_field("key"));
                            }
                            key = Some(map.next_value()?);
                        }
                        "value" => {
                            if value.is_some() {
                                return Err(serde::de::Error::duplicate_field("value"));
                            }
                            value = Some(map.next_value()?);
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ImportEntry {
                    key: key.ok_or_else(|| serde::de::Error::missing_field("key"))?,
                    value: value.ok_or_else(|| serde::de::Error::missing_field("value"))?,
                })
            }
        }

        deserializer.deserialize_map(ImportEntryVisitor)
    }
}

fn parse_import_entry(line: &str) -> std::result::Result<(String, String), String> {
    serde_json::from_str::<ImportEntry>(line)
        .map(|entry| (entry.key, entry.value))
        .map_err(|error| error.to_string())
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
        } => commands::brief(&mut store, scope, set, constraints, verification, json),
        ContextCommand::Import {
            scope,
            file,
            worker,
            worker_id,
            json,
        } => commands::import(&mut store, scope, file, worker, worker_id, json),
        ContextCommand::Set {
            key,
            value,
            scope,
            worker,
            worker_id,
            json,
        } => commands::set(&mut store, key, value, scope, worker, worker_id, json),
        ContextCommand::Get {
            key,
            scope,
            json,
        } => commands::get(&mut store, key, scope, json),
        ContextCommand::List {
            scope,
            json,
        } => commands::list(&mut store, scope, json),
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
        } => commands::handoff(&mut store, scope, summary, files, branch, status, questions, worker, worker_id, json),
        ContextCommand::Watch {
            scope,
            json,
            after,
            once,
            interval_ms,
        } => commands::watch(&mut store, scope, json, after, once, interval_ms),
        ContextCommand::Preamble {
            scope,
            max_bytes,
        } => commands::preamble(&mut store, scope, max_bytes),
    }
}

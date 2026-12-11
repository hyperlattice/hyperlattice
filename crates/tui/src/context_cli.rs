#![allow(unused_imports)]
use chrono::Utc;
use clap::{Subcommand, ValueEnum};
use eyre::{Result, bail, eyre};
use hl_core::{
    ContextScope, ContextUpdateKind, HandoffRecord, OrchestrationRunId, OwnershipRecord, ProjectId,
    VerificationStatus, WorkerId, WorkerLabel,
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
            let trimmed = project.trim();
            let project = trimmed.strip_prefix("project:").unwrap_or(trimmed);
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CliContextUpdateKind {
    Brief,
    Entry,
    Handoff,
    Ownership,
}

impl From<CliContextUpdateKind> for ContextUpdateKind {
    fn from(value: CliContextUpdateKind) -> Self {
        match value {
            CliContextUpdateKind::Brief => Self::Brief,
            CliContextUpdateKind::Entry => Self::Entry,
            CliContextUpdateKind::Handoff => Self::Handoff,
            CliContextUpdateKind::Ownership => Self::Ownership,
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
            requires = "set",
            help = "Constraint to include when setting the brief"
        )]
        constraints: Vec<String>,
        #[arg(
            long = "verify",
            requires = "set",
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
        #[arg(long, help = "Print key metadata without loading the value")]
        metadata: bool,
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
            help = "Include full entry values in JSON output"
        )]
        values: bool,
        #[arg(long, help = "Only list this exact key; repeat for multiple keys")]
        key: Vec<String>,
        #[arg(
            long,
            help = "Only list keys with this prefix; repeat for multiple prefixes"
        )]
        prefix: Vec<String>,
        #[arg(long, help = "Resume listing after this key")]
        after: Option<String>,
        #[arg(long, help = "Maximum entries to print")]
        limit: Option<usize>,
        #[arg(long, help = "Print only the number of matching entries")]
        count: bool,
    },
    #[command(about = "Print shared context statistics")]
    Stats {
        #[command(flatten)]
        scope: ContextScopeArgs,
        #[arg(long, help = "Print machine-readable JSON")]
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
        #[arg(
            long,
            value_enum,
            help = "Only print this update kind; repeat for multiple kinds"
        )]
        kind: Vec<CliContextUpdateKind>,
        #[arg(
            long,
            help = "Only print updates for this entry key; repeat for multiple keys"
        )]
        key: Vec<String>,
        #[arg(
            long,
            help = "Only print updates for entry keys with this prefix; repeat for multiple prefixes"
        )]
        key_prefix: Vec<String>,
        #[arg(
            long,
            help = "Only print handoff or ownership updates for this canonical worker UUID; repeat for multiple workers"
        )]
        worker: Vec<String>,
        #[arg(long, help = "Only print the latest update for each subject")]
        coalesce: bool,
        #[arg(
            long,
            help = "Print the number of currently available matching updates and exit"
        )]
        count: bool,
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
                .trim()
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
                    .trim()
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

fn json_terminal_safe(value: &impl serde::Serialize) -> Result<String> {
    let serialized = serde_json::to_string(value)?;
    let mut safe = String::with_capacity(serialized.len());
    for character in serialized.chars() {
        if character == '\u{7f}' || matches!(character as u32, 0x80..=0x9f) {
            safe.push_str(&format!("\\u{:04x}", character as u32));
        } else {
            safe.push(character);
        }
    }
    Ok(safe)
}

fn write_json_entry(
    result: std::io::Result<()>,
    entry: &impl serde::Serialize,
) -> std::io::Result<()> {
    result.and_then(|()| {
        let stdout = std::io::stdout();
        let mut out = stdout.lock();
        out.write_all(
            json_terminal_safe(entry)
                .map_err(std::io::Error::other)?
                .as_bytes(),
        )?;
        out.write_all(b"\n")?;
        out.flush()
    })
}

fn print_json_line(value: &impl serde::Serialize) -> Result<()> {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    out.write_all(json_terminal_safe(value)?.as_bytes())?;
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
            metadata,
        } => commands::get(&mut store, key, scope, json, metadata),
        ContextCommand::List {
            scope,
            json,
            values,
            key,
            prefix,
            after,
            limit,
            count,
        } => commands::list(
            &mut store, scope, json, values, key, prefix, after, limit, count,
        ),
        ContextCommand::Stats { scope, json } => commands::stats(&mut store, scope, json),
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
        } => commands::handoff(
            &mut store, scope, summary, files, branch, status, questions, worker, worker_id, json,
        ),
        ContextCommand::Handoffs {
            scope,
            json,
            full,
            limit,
        } => commands::handoffs(&mut store, scope, json, full, limit),
        ContextCommand::Own {
            scope,
            globs,
            worktree,
            branch,
            worker,
            worker_id,
            json,
        } => commands::own(
            &mut store, scope, globs, worktree, branch, worker, worker_id, json,
        ),
        ContextCommand::Ownership { scope, json } => commands::ownership(&mut store, scope, json),
        ContextCommand::Watch {
            scope,
            json,
            after,
            once,
            kind,
            key,
            key_prefix,
            worker,
            coalesce,
            count,
            interval_ms,
        } => commands::watch(
            &mut store,
            scope,
            json,
            after,
            once,
            kind,
            key,
            key_prefix,
            worker,
            coalesce,
            count,
            interval_ms,
        ),
        ContextCommand::Preamble { scope, max_bytes } => {
            commands::preamble(&mut store, scope, max_bytes)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Debug, Parser)]
    struct TestCli {
        #[command(subcommand)]
        command: ContextCommand,
    }

    #[test]
    fn brief_metadata_requires_setting_the_brief() {
        let run = OrchestrationRunId::from_u128(42).to_string();
        assert!(
            TestCli::try_parse_from(
                ["context", "brief", "--run", &run, "--constraint", "bounded",]
            )
            .is_err()
        );
        assert!(
            TestCli::try_parse_from([
                "context",
                "brief",
                "--run",
                &run,
                "--set",
                "goal",
                "--constraint",
                "bounded",
                "--verify",
                "cargo test",
            ])
            .is_ok()
        );
    }

    #[test]
    fn project_scope_accepts_prefixed_uuid() {
        let project = ProjectId::from_u128(4242);
        let scope = ContextScopeArgs {
            run: None,
            project: Some(format!("project:{project}")),
        };
        assert_eq!(scope.resolve().unwrap(), ContextScope::Project(project));
    }

    #[test]
    fn explicit_worker_id_is_trimmed() {
        let worker = WorkerId::from_u128(4242);
        let (_label, parsed) =
            context_worker(Some("worker-a".to_owned()), Some(format!("  {worker}  "))).unwrap();
        assert_eq!(parsed, worker);
    }

    #[test]
    fn json_output_escapes_terminal_control_characters_without_changing_json() {
        let encoded = json_terminal_safe(&serde_json::json!({
            "value": "del\u{7f}c1\u{85}newline\n"
        }))
        .unwrap();
        assert!(!encoded.contains('\u{7f}'), "{encoded}");
        assert!(!encoded.contains('\u{85}'), "{encoded}");
        assert!(encoded.contains("\\u007f"), "{encoded}");
        assert!(encoded.contains("\\u0085"), "{encoded}");
        let parsed: serde_json::Value = serde_json::from_str(&encoded).unwrap();
        assert_eq!(
            parsed["value"].as_str().unwrap(),
            "del\u{7f}c1\u{85}newline\n"
        );
    }
}

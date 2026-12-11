#![allow(unused_imports)]
#![allow(clippy::too_many_arguments)]
use super::*;
use chrono::Utc;
use eyre::{Result, bail, eyre};
use std::io::Write;
use std::path::PathBuf;

#[allow(clippy::too_many_arguments)]
pub(super) fn brief(
    store: &mut ContextStore,
    scope: ContextScopeArgs,
    set: Option<String>,
    constraints: Vec<String>,
    verification: Vec<String>,
    json: bool,
) -> Result<()> {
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
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn import(
    store: &mut ContextStore,
    scope: ContextScopeArgs,
    file: Option<PathBuf>,
    worker: Option<String>,
    worker_id: Option<String>,
    json: bool,
) -> Result<()> {
    let scope = scope.resolve()?;
    let (_label, worker_id) = context_worker(worker, worker_id)?;
    let stdin = std::io::stdin();
    let mut stdin = stdin.lock();
    let mut file = file
        .map(|path| {
            std::fs::File::open(&path)
                .map(BufReader::new)
                .map_err(|error| {
                    eyre!(
                        "cannot open context import file {}: {error}",
                        path.display()
                    )
                })
        })
        .transpose()?;
    let input: &mut dyn BufRead = if let Some(file) = file.as_mut() {
        file
    } else {
        &mut stdin
    };
    let mut spool = tempfile::NamedTempFile::new()
        .map_err(|error| eyre!("cannot create context import spool: {error}"))?;
    std::io::copy(input, spool.as_file_mut())
        .map_err(|error| eyre!("cannot spool context import input: {error}"))?;
    spool
        .as_file_mut()
        .flush()
        .map_err(|error| eyre!("cannot spool context import input: {error}"))?;
    let input = BufReader::new(
        spool
            .reopen()
            .map_err(|error| eyre!("cannot reread context import input: {error}"))?,
    );
    let entries = input.lines().enumerate().filter_map(|(index, line)| {
        let line = match line {
            Ok(line) => line,
            Err(error) => {
                return Some(Err(ContextError::InvalidInput(format!(
                    "cannot read context import line {}: {error}",
                    index + 1
                ))));
            }
        };
        if line.trim().is_empty() {
            return None;
        }
        Some(parse_import_entry(&line).map_err(|error| {
            ContextError::InvalidInput(format!(
                "invalid context entry JSON on import line {}: {error}",
                index + 1
            ))
        }))
    });
    let imported = store
        .try_set_entries(scope, entries, Some(&worker_id))
        .map_err(|error| eyre!("{error}"))?;
    if json {
        print_json_line(&serde_json::json!({ "imported": imported }))?;
    } else {
        println!("Imported {imported} context entries");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn set(
    store: &mut ContextStore,
    key: String,
    value: String,
    scope: ContextScopeArgs,
    worker: Option<String>,
    worker_id: Option<String>,
    json: bool,
) -> Result<()> {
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
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn get(
    store: &mut ContextStore,
    key: String,
    scope: ContextScopeArgs,
    json: bool,
    metadata: bool,
) -> Result<()> {
    let scope = scope.resolve()?;
    if metadata {
        let entry = store
            .entry_summary(scope, &key)
            .map_err(|error| eyre!("{error}"))?
            .ok_or_else(|| eyre!("no context entry named {key}"))?;
        if json {
            print_json_line(&entry)?;
        } else {
            writeln!(
                std::io::stdout().lock(),
                "{}\tv{}",
                entry.key,
                entry.version
            )?;
        }
        return Ok(());
    }
    let entry = store
        .entry(scope, &key)
        .map_err(|error| eyre!("{error}"))?
        .ok_or_else(|| eyre!("no context entry named {key}"))?;
    if json {
        print_json_line(&entry)?;
    } else {
        println!("{}", terminal_safe(&entry.value));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn list(
    store: &mut ContextStore,
    scope: ContextScopeArgs,
    json: bool,
    values: bool,
    key: Vec<String>,
    prefix: Vec<String>,
    after: Option<String>,
    limit: Option<usize>,
    count: bool,
) -> Result<()> {
    let scope = scope.resolve()?;
    if count {
        if values || after.is_some() || limit.is_some() {
            bail!("--count cannot be combined with --values, --after, or --limit");
        }
        let all = [String::new()];
        let prefixes = if key.is_empty() && prefix.is_empty() {
            &all[..]
        } else {
            &prefix[..]
        };
        let count = store
            .count_entry_keys_and_prefixes(scope, &key, prefixes)
            .map_err(|error| eyre!("{error}"))?;
        if json {
            print_json_line(&serde_json::json!({ "count": count }))?;
        } else {
            println!("{count}");
        }
        return Ok(());
    }
    let paged = !key.is_empty() || !prefix.is_empty() || after.is_some() || limit.is_some();
    if paged {
        let limit = limit.unwrap_or(100);
        if values {
            let entries = if key.is_empty() && prefix.is_empty() {
                store
                    .entry_page(scope, None, after.as_deref(), limit)
                    .map_err(|error| eyre!("{error}"))?
            } else if key.is_empty() {
                store
                    .entry_page_prefixes(scope, &prefix, after.as_deref(), limit)
                    .map_err(|error| eyre!("{error}"))?
            } else {
                store
                    .entry_page_keys_and_prefixes(scope, &key, &prefix, after.as_deref(), limit)
                    .map_err(|error| eyre!("{error}"))?
            };
            for entry in entries {
                print_json_line(&entry)?;
            }
        } else {
            let entries = if key.is_empty() && prefix.is_empty() {
                store
                    .entry_summary_page(scope, None, after.as_deref(), limit)
                    .map_err(|error| eyre!("{error}"))?
            } else if key.is_empty() {
                store
                    .entry_summary_page_prefixes(scope, &prefix, after.as_deref(), limit)
                    .map_err(|error| eyre!("{error}"))?
            } else {
                store
                    .entry_summary_page_keys_and_prefixes(
                        scope,
                        &key,
                        &prefix,
                        after.as_deref(),
                        limit,
                    )
                    .map_err(|error| eyre!("{error}"))?
            };
            for entry in entries {
                if json {
                    print_json_line(&entry)?;
                } else {
                    writeln!(
                        std::io::stdout().lock(),
                        "{}\tv{}",
                        entry.key,
                        entry.version
                    )?;
                }
            }
        }
    } else if json {
        let written = if values {
            store
                .fold_entries(scope, Ok(()), |result, entry| {
                    write_json_entry(result, &entry)
                })
                .map_err(|error| eyre!("{error}"))?
        } else {
            store
                .fold_entry_summaries(scope, Ok(()), |result, entry| {
                    write_json_entry(result, &entry)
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
                    result.and_then(|()| writeln!(std::io::stdout().lock(), "{key}\tv{version}"))
                },
            )
            .map_err(|error| eyre!("{error}"))?;
        written?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn stats(store: &mut ContextStore, scope: ContextScopeArgs, json: bool) -> Result<()> {
    let scope = scope.resolve()?;
    let stats = store.stats(scope).map_err(|error| eyre!("{error}"))?;
    if json {
        print_json_line(&stats)?;
    } else {
        let mut out = std::io::stdout().lock();
        writeln!(out, "entries\t{}", stats.entries)?;
        writeln!(out, "handoffs\t{}", stats.handoffs)?;
        writeln!(out, "ownership\t{}", stats.ownership)?;
        writeln!(out, "latest_sequence\t{}", stats.latest_sequence)?;
        writeln!(out, "brief\t{}", if stats.has_brief { "yes" } else { "no" })?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handoff(
    store: &mut ContextStore,
    scope: ContextScopeArgs,
    summary: String,
    files: Vec<PathBuf>,
    branch: Option<String>,
    status: CliVerificationStatus,
    questions: Vec<String>,
    worker: Option<String>,
    worker_id: Option<String>,
    json: bool,
) -> Result<()> {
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
    store
        .record_handoff(scope, &handoff, &label)
        .map_err(|error| eyre!("{error}"))?;
    if json {
        print_json_line(&handoff)?;
    } else {
        println!("Recorded handoff for {}", terminal_safe(&label.to_string()));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn own(
    store: &mut ContextStore,
    scope: ContextScopeArgs,
    globs: Vec<String>,
    worktree: Option<PathBuf>,
    branch: Option<String>,
    worker: Option<String>,
    worker_id: Option<String>,
    json: bool,
) -> Result<()> {
    let scope = scope.resolve()?;
    if globs.is_empty() {
        bail!("pass at least one --glob");
    }
    let (label, worker_id) = context_worker(worker, worker_id)?;
    let worktree = match worktree {
        Some(worktree) => worktree,
        None => std::env::current_dir()
            .map_err(|error| eyre!("cannot resolve current worktree: {error}"))?,
    };
    let ownership = OwnershipRecord {
        worker: worker_id,
        label: label.clone(),
        worktree,
        branch: branch.map(Into::into),
        globs: globs.into_iter().map(Into::into).collect(),
    };
    store
        .set_ownership(scope, &ownership)
        .map_err(|error| eyre!("{error}"))?;
    if json {
        print_json_line(&ownership)?;
    } else {
        println!(
            "Recorded ownership for {}",
            terminal_safe(&label.to_string())
        );
    }
    Ok(())
}

pub(super) fn ownership(
    store: &mut ContextStore,
    scope: ContextScopeArgs,
    json: bool,
) -> Result<()> {
    let scope = scope.resolve()?;
    let written = store
        .fold_ownership(scope, Ok(()), |result: std::io::Result<()>, ownership| {
            result.and_then(|()| {
                let stdout = std::io::stdout();
                let mut out = stdout.lock();
                if json {
                    serde_json::to_writer(&mut out, &ownership).map_err(std::io::Error::other)?;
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
    Ok(())
}

pub(super) fn handoffs(
    store: &mut ContextStore,
    scope: ContextScopeArgs,
    json: bool,
    full: bool,
    limit: usize,
) -> Result<()> {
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
                                handoff.verification_status.slug(),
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
                    handoff.verification_status.slug(),
                    terminal_safe(&handoff.summary_preview),
                    handoff.updated_at.to_rfc3339()
                )?;
            }
        }
        out.flush()?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn watch(
    store: &mut ContextStore,
    scope: ContextScopeArgs,
    json: bool,
    after: Option<u64>,
    once: bool,
    kind: Vec<CliContextUpdateKind>,
    key: Vec<String>,
    key_prefix: Vec<String>,
    worker: Vec<String>,
    coalesce: bool,
    count: bool,
    interval_ms: u64,
) -> Result<()> {
    let scope = scope.resolve()?;
    let mut sequence = match after {
        Some(after) => after,
        None if count => 0,
        None => store
            .latest_sequence(scope)
            .map_err(|error| eyre!("{error}"))?,
    };
    let update_kinds = kind
        .iter()
        .map(|kind| (*kind).into())
        .collect::<Vec<ContextUpdateKind>>();
    let mut workers = Vec::with_capacity(worker.len());
    for worker in &worker {
        workers.push(
            worker
                .parse::<WorkerId>()
                .map_err(|error| eyre!("invalid worker id: {error}"))?,
        );
    }
    if !worker.is_empty() {
        if !key.is_empty() || !key_prefix.is_empty() {
            bail!("--worker cannot be combined with --key or --key-prefix");
        }
        if kind.is_empty()
            || kind.iter().any(|kind| {
                !matches!(
                    *kind,
                    CliContextUpdateKind::Handoff | CliContextUpdateKind::Ownership
                )
            })
        {
            bail!("--worker requires --kind handoff or --kind ownership");
        }
    } else if (!key.is_empty() || !key_prefix.is_empty())
        && kind.iter().any(|kind| *kind != CliContextUpdateKind::Entry)
    {
        let filter = if key.is_empty() {
            "--key-prefix"
        } else {
            "--key"
        };
        bail!("{filter} can only be combined with --kind entry");
    }
    const WATCH_BATCH_SIZE: usize = 100;
    loop {
        if count {
            let count = if !worker.is_empty() {
                if coalesce {
                    store
                        .count_coalesced_updates_since_worker_kinds(
                            scope,
                            &update_kinds,
                            &workers,
                            sequence,
                        )
                        .map_err(|error| eyre!("{error}"))?
                } else {
                    store
                        .count_updates_since_worker_kinds(scope, &update_kinds, &workers, sequence)
                        .map_err(|error| eyre!("{error}"))?
                }
            } else if !key.is_empty() || !key_prefix.is_empty() {
                if coalesce {
                    store
                        .count_coalesced_entry_updates_since_keys_and_prefixes(
                            scope,
                            &key,
                            &key_prefix,
                            sequence,
                        )
                        .map_err(|error| eyre!("{error}"))?
                } else {
                    store
                        .count_entry_updates_since_keys_and_prefixes(
                            scope,
                            &key,
                            &key_prefix,
                            sequence,
                        )
                        .map_err(|error| eyre!("{error}"))?
                }
            } else {
                match (kind.len(), coalesce) {
                    (0, true) => store
                        .count_coalesced_updates_since(scope, sequence)
                        .map_err(|error| eyre!("{error}"))?,
                    (0, false) => store
                        .count_updates_since(scope, sequence)
                        .map_err(|error| eyre!("{error}"))?,
                    (1, true) => store
                        .count_coalesced_updates_since_kinds(scope, &[kind[0].into()], sequence)
                        .map_err(|error| eyre!("{error}"))?,
                    (1, false) => store
                        .count_updates_since_kinds(scope, &[kind[0].into()], sequence)
                        .map_err(|error| eyre!("{error}"))?,
                    (_, true) => store
                        .count_coalesced_updates_since_kinds(scope, &update_kinds, sequence)
                        .map_err(|error| eyre!("{error}"))?,
                    (_, false) => store
                        .count_updates_since_kinds(scope, &update_kinds, sequence)
                        .map_err(|error| eyre!("{error}"))?,
                }
            };
            if json {
                print_json_line(&serde_json::json!({ "count": count }))?;
            } else {
                println!("{count}");
            }
            break;
        }
        let updates = if !worker.is_empty() {
            if coalesce {
                store
                    .coalesced_updates_since_worker_kinds(
                        scope,
                        &update_kinds,
                        &workers,
                        sequence,
                        WATCH_BATCH_SIZE,
                    )
                    .map_err(|error| eyre!("{error}"))?
            } else {
                store
                    .updates_since_worker_kinds(
                        scope,
                        &update_kinds,
                        &workers,
                        sequence,
                        WATCH_BATCH_SIZE,
                    )
                    .map_err(|error| eyre!("{error}"))?
            }
        } else if !key.is_empty() || !key_prefix.is_empty() {
            if coalesce {
                store
                    .coalesced_entry_updates_since_keys_and_prefixes(
                        scope,
                        &key,
                        &key_prefix,
                        sequence,
                        WATCH_BATCH_SIZE,
                    )
                    .map_err(|error| eyre!("{error}"))?
            } else {
                store
                    .entry_updates_since_keys_and_prefixes(
                        scope,
                        &key,
                        &key_prefix,
                        sequence,
                        WATCH_BATCH_SIZE,
                    )
                    .map_err(|error| eyre!("{error}"))?
            }
        } else {
            match (kind.len(), coalesce) {
                (0, true) => store
                    .coalesced_updates_since(scope, sequence, WATCH_BATCH_SIZE)
                    .map_err(|error| eyre!("{error}"))?,
                (0, false) => store
                    .updates_since(scope, sequence, WATCH_BATCH_SIZE)
                    .map_err(|error| eyre!("{error}"))?,
                (1, true) => store
                    .coalesced_updates_since_kind(scope, kind[0].into(), sequence, WATCH_BATCH_SIZE)
                    .map_err(|error| eyre!("{error}"))?,
                (1, false) => store
                    .updates_since_kind(scope, kind[0].into(), sequence, WATCH_BATCH_SIZE)
                    .map_err(|error| eyre!("{error}"))?,
                (_, true) => store
                    .coalesced_updates_since_kinds(scope, &update_kinds, sequence, WATCH_BATCH_SIZE)
                    .map_err(|error| eyre!("{error}"))?,
                (_, false) => store
                    .updates_since_kinds(scope, &update_kinds, sequence, WATCH_BATCH_SIZE)
                    .map_err(|error| eyre!("{error}"))?,
            }
        };
        let page_len = updates.len();
        for update in updates {
            sequence = sequence.max(update.sequence);
            if json {
                print_json_line(&update_json(&update))?;
            } else {
                writeln!(
                    std::io::stdout().lock(),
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
                )?;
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
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn preamble(
    store: &mut ContextStore,
    scope: ContextScopeArgs,
    max_bytes: usize,
) -> Result<()> {
    let scope = scope.resolve()?;
    if max_bytes == 0 {
        bail!("--max-bytes must be at least 1");
    }
    let preamble = store
        .render_preamble(scope, max_bytes)
        .map_err(|error| eyre!("{error}"))?;
    print!("{}", truncate_bytes(&terminal_safe(&preamble), max_bytes));
    Ok(())
}

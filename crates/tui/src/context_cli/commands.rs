#![allow(unused_imports)]
#![allow(clippy::too_many_arguments)]
use super::*;
use chrono::Utc;
use eyre::{Result, bail, eyre};
use std::io::Write;
use std::path::PathBuf;

#[allow(clippy::too_many_arguments)]
pub(super) fn brief(store: &mut ContextStore, scope: ContextScopeArgs, set: Option<String>, constraints: Vec<String>, verification: Vec<String>, json: bool) -> Result<()> {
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
pub(super) fn set(store: &mut ContextStore, key: String, value: String, scope: ContextScopeArgs, worker: Option<String>, worker_id: Option<String>, json: bool) -> Result<()> {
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
pub(super) fn get(store: &mut ContextStore, key: String, scope: ContextScopeArgs, json: bool) -> Result<()> {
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
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn list(store: &mut ContextStore, scope: ContextScopeArgs, json: bool, values: bool, key: Vec<String>, prefix: Vec<String>, after: Option<String>, limit: Option<usize>, count: bool) -> Result<()> {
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
                            .entry_page_keys_and_prefixes(
                                scope,
                                &key,
                                &prefix,
                                after.as_deref(),
                                limit,
                            )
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
                            result.and_then(|()| {
                                writeln!(std::io::stdout().lock(), "{key}\tv{version}")
                            })
                        },
                    )
                    .map_err(|error| eyre!("{error}"))?;
                written?;
            }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handoff(store: &mut ContextStore, scope: ContextScopeArgs, summary: String, files: Vec<PathBuf>, branch: Option<String>, status: CliVerificationStatus, questions: Vec<String>, worker: Option<String>, worker_id: Option<String>, json: bool) -> Result<()> {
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
pub(super) fn watch(store: &mut ContextStore, scope: ContextScopeArgs, json: bool, after: Option<u64>, once: bool, interval_ms: u64) -> Result<()> {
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
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn preamble(store: &mut ContextStore, scope: ContextScopeArgs, max_bytes: usize) -> Result<()> {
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


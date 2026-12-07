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
                if json {
                    let brief = store
                        .merge_brief(scope, &goal, constraints, verification)
                        .map_err(|error| eyre!("{error}"))?;
                    print_json_line(&brief)?;
                } else {
                    store
                        .merge_brief_compact(scope, &goal, constraints, verification)
                        .map_err(|error| eyre!("{error}"))?;
                    println!("Updated shared brief");
                }
                return Ok(());
            }
            if json {
                struct BriefJsonOutputState {
                    result: std::io::Result<()>,
                    value_open: bool,
                    constraints_started: bool,
                    constraints_closed: bool,
                    constraint_count: usize,
                    verification_started: bool,
                    verification_count: usize,
                    updated_at: Option<chrono::DateTime<Utc>>,
                }
                let write_chunk = |result: std::io::Result<()>, chunk: &str| {
                    result.and_then(|()| {
                        let stdout = std::io::stdout();
                        let mut out = stdout.lock();
                        let encoded =
                            serde_json::to_string(chunk).map_err(std::io::Error::other)?;
                        out.write_all(&encoded.as_bytes()[1..encoded.len() - 1])?;
                        out.flush()
                    })
                };
                let written = store
                    .fold_brief_chunk_streams(
                        scope,
                        BriefJsonOutputState {
                            result: Ok(()),
                            value_open: false,
                            constraints_started: false,
                            constraints_closed: false,
                            constraint_count: 0,
                            verification_started: false,
                            verification_count: 0,
                            updated_at: None,
                        },
                        |mut state, updated_at| {
                            state.result = state.result.and_then(|()| {
                                let stdout = std::io::stdout();
                                let mut out = stdout.lock();
                                out.write_all(b"{\"goal\":\"")?;
                                out.flush()
                            });
                            state.value_open = true;
                            state.updated_at = Some(updated_at);
                            state
                        },
                        |mut state, kind, _index| {
                            state.result = state.result.and_then(|()| {
                                let stdout = std::io::stdout();
                                let mut out = stdout.lock();
                                if state.value_open {
                                    out.write_all(b"\"")?;
                                }
                                if kind == "constraint" {
                                    if !state.constraints_started {
                                        out.write_all(b",\"constraints\":[")?;
                                        state.constraints_started = true;
                                    }
                                    if state.constraint_count > 0 {
                                        out.write_all(b",")?;
                                    }
                                    state.constraint_count += 1;
                                } else {
                                    if state.constraints_started && !state.constraints_closed {
                                        out.write_all(b"]")?;
                                        state.constraints_closed = true;
                                    }
                                    if !state.verification_started {
                                        out.write_all(b",\"verification_commands\":[")?;
                                        state.verification_started = true;
                                    }
                                    if state.verification_count > 0 {
                                        out.write_all(b",")?;
                                    }
                                    state.verification_count += 1;
                                }
                                out.write_all(b"\"")?;
                                out.flush()
                            });
                            state.value_open = state.result.is_ok();
                            state
                        },
                        |mut state, chunk| {
                            state.result = write_chunk(state.result, chunk);
                            state
                        },
                    )
                    .map_err(|error| eyre!("{error}"))?
                    .ok_or_else(|| eyre!("no shared brief exists for {scope}"))?;
                written.result.and_then(|()| {
                    let stdout = std::io::stdout();
                    let mut out = stdout.lock();
                    if written.value_open {
                        out.write_all(b"\"")?;
                    }
                    if written.constraints_started && !written.constraints_closed {
                        out.write_all(b"]")?;
                    }
                    if written.verification_started {
                        out.write_all(b"]")?;
                    }
                    if let Some(updated_at) = written.updated_at {
                        out.write_all(b",\"updated_at\":")?;
                        serde_json::to_writer(&mut out, &updated_at)
                            .map_err(std::io::Error::other)?;
                    }
                    out.write_all(b"}\n")?;
                    out.flush()
                })?;
            } else {
                struct BriefHumanOutputState {
                    result: std::io::Result<()>,
                    constraints_started: bool,
                    verification_started: bool,
                }
                let written = store
                    .fold_brief_chunk_streams(
                        scope,
                        BriefHumanOutputState {
                            result: Ok(()),
                            constraints_started: false,
                            verification_started: false,
                        },
                        |mut state, _updated_at| {
                            state.result = state.result.and_then(|()| {
                                let stdout = std::io::stdout();
                                let mut out = stdout.lock();
                                out.flush()
                            });
                            state
                        },
                        |mut state, kind, _index| {
                            state.result = state.result.and_then(|()| {
                                let stdout = std::io::stdout();
                                let mut out = stdout.lock();
                                out.write_all(b"\n")?;
                                if kind == "constraint" {
                                    if !state.constraints_started {
                                        out.write_all(b"Constraints:\n")?;
                                        state.constraints_started = true;
                                    }
                                } else if !state.verification_started {
                                    out.write_all(b"Verification:\n")?;
                                    state.verification_started = true;
                                }
                                out.write_all(b"- ")?;
                                out.flush()
                            });
                            state
                        },
                        |mut state, chunk| {
                            state.result = state.result.and_then(|()| {
                                let stdout = std::io::stdout();
                                let mut out = stdout.lock();
                                out.write_all(terminal_safe(chunk).as_bytes())?;
                                out.flush()
                            });
                            state
                        },
                    )
                    .map_err(|error| eyre!("{error}"))?
                    .ok_or_else(|| eyre!("no shared brief exists for {scope}"))?;
                written.result.and_then(|()| {
                    let stdout = std::io::stdout();
                    let mut out = stdout.lock();
                    out.write_all(b"\n")?;
                    out.flush()
                })?;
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
            struct EntryOutputState {
                result: std::io::Result<()>,
                metadata: Option<ContextEntryMetadata>,
            }
            let written = store
                .stream_entry_chunks(
                    scope,
                    &key,
                    EntryOutputState {
                        result: Ok(()),
                        metadata: None,
                    },
                    |mut state, metadata| {
                        state.result = state.result.and_then(|()| {
                            if json {
                                let stdout = std::io::stdout();
                                let mut out = stdout.lock();
                                out.write_all(b"{\"key\":")?;
                                serde_json::to_writer(&mut out, &key)
                                    .map_err(std::io::Error::other)?;
                                out.write_all(b",\"value\":\"")?;
                                out.flush()
                            } else {
                                Ok(())
                            }
                        });
                        state.metadata = Some(metadata.clone());
                        state
                    },
                    |mut state, chunk| {
                        state.result = state.result.and_then(|()| {
                            let stdout = std::io::stdout();
                            let mut out = stdout.lock();
                            if json {
                                let encoded =
                                    serde_json::to_string(chunk).map_err(std::io::Error::other)?;
                                out.write_all(&encoded.as_bytes()[1..encoded.len() - 1])?;
                            } else {
                                write!(out, "{}", terminal_safe(chunk))?;
                            }
                            out.flush()
                        });
                        state
                    },
                )
                .map_err(|error| eyre!("{error}"))?
                .ok_or_else(|| eyre!("no context entry named {key}"))?;
            written.result.and_then(|()| {
                let stdout = std::io::stdout();
                let mut out = stdout.lock();
                if json {
                    let metadata = written
                        .metadata
                        .as_ref()
                        .ok_or_else(|| std::io::Error::other("missing entry metadata"))?;
                    out.write_all(b"\"")?;
                    if let Some(author_worker) = &metadata.author_worker {
                        out.write_all(b",\"author_worker\":")?;
                        serde_json::to_writer(&mut out, author_worker)
                            .map_err(std::io::Error::other)?;
                    }
                    write!(out, ",\"version\":{},\"updated_at\":", metadata.version)?;
                    serde_json::to_writer(&mut out, &metadata.updated_at)
                        .map_err(std::io::Error::other)?;
                    out.write_all(b"}\n")?;
                } else {
                    out.write_all(b"\n")?;
                }
                out.flush()
            })?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn list(store: &mut ContextStore, scope: ContextScopeArgs, json: bool, full: bool) -> Result<()> {
            let scope = scope.resolve()?;
            if json {
                let written = if full {
                    fn close_entry_json(
                        out: &mut impl Write,
                        metadata: &ContextEntryMetadata,
                        in_value: bool,
                    ) -> std::io::Result<()> {
                        if in_value {
                            out.write_all(b"\"")?;
                        }
                        if let Some(author_worker) = &metadata.author_worker {
                            out.write_all(b",\"author_worker\":")?;
                            serde_json::to_writer(&mut *out, author_worker)
                                .map_err(std::io::Error::other)?;
                        }
                        write!(out, ",\"version\":{},\"updated_at\":", metadata.version)?;
                        serde_json::to_writer(&mut *out, &metadata.updated_at)
                            .map_err(std::io::Error::other)?;
                        out.write_all(b"}")
                    }
                    struct EntryListOutputState {
                        result: std::io::Result<()>,
                        open: bool,
                        in_value: bool,
                        metadata: Option<ContextEntryMetadata>,
                    }
                    let written = store
                        .fold_entry_chunk_streams(
                            scope,
                            EntryListOutputState {
                                result: Ok(()),
                                open: false,
                                in_value: false,
                                metadata: None,
                            },
                            |state, key, metadata| {
                                let EntryListOutputState {
                                    result,
                                    open,
                                    in_value,
                                    metadata: previous_metadata,
                                } = state;
                                let result = result.and_then(|()| {
                                    let stdout = std::io::stdout();
                                    let mut out = stdout.lock();
                                    if open {
                                        let previous_metadata =
                                            previous_metadata.as_ref().ok_or_else(|| {
                                                std::io::Error::other("missing entry metadata")
                                            })?;
                                        close_entry_json(&mut out, previous_metadata, in_value)?;
                                        out.write_all(b"\n")?;
                                    }
                                    out.write_all(b"{\"key\":")?;
                                    serde_json::to_writer(&mut out, key)
                                        .map_err(std::io::Error::other)?;
                                    out.write_all(b",\"value\":\"")?;
                                    out.flush()
                                });
                                EntryListOutputState {
                                    result,
                                    open: true,
                                    in_value: true,
                                    metadata: Some(metadata.clone()),
                                }
                            },
                            |mut state, chunk| {
                                state.result = state.result.and_then(|()| {
                                    let stdout = std::io::stdout();
                                    let mut out = stdout.lock();
                                    let encoded = serde_json::to_string(chunk)
                                        .map_err(std::io::Error::other)?;
                                    out.write_all(&encoded.as_bytes()[1..encoded.len() - 1])?;
                                    out.flush()
                                });
                                state
                            },
                        )
                        .map_err(|error| eyre!("{error}"))?;
                    if written.open {
                        written.result.and_then(|()| {
                            let stdout = std::io::stdout();
                            let mut out = stdout.lock();
                            let metadata = written
                                .metadata
                                .as_ref()
                                .ok_or_else(|| std::io::Error::other("missing entry metadata"))?;
                            close_entry_json(&mut out, metadata, written.in_value)?;
                            out.write_all(b"\n")?;
                            out.flush()
                        })
                    } else {
                        written.result
                    }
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
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn own(store: &mut ContextStore, scope: ContextScopeArgs, globs: Vec<String>, worktree: Option<PathBuf>, branch: Option<String>, worker: Option<String>, worker_id: Option<String>, json: bool) -> Result<()> {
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
            let overlaps = store
                .claim_ownership(scope, &ownership)
                .map_err(|error| eyre!("{error}"))?;
            if json {
                print_json_line(&serde_json::json!({
                    "ownership": ownership,
                    "overlaps": overlaps,
                }))?;
            } else {
                println!(
                    "Recorded ownership for {}",
                    terminal_safe(&label.to_string())
                );
                for overlap in &overlaps {
                    eprintln!(
                        "warning: {} may overlap {} owned by {}",
                        terminal_safe(&overlap.requested_glob),
                        terminal_safe(&overlap.owned_glob),
                        terminal_safe(&overlap.label.to_string())
                    );
                }
            }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn overlaps(store: &mut ContextStore, scope: ContextScopeArgs, globs: Vec<String>, worker: Option<String>, worker_id: Option<String>, json: bool) -> Result<()> {
            let scope = scope.resolve()?;
            if globs.is_empty() {
                bail!("pass at least one --glob");
            }
            let exclude_worker = resolve_overlap_exclusion(store, scope, worker, worker_id)?;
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
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn check_edits(store: &mut ContextStore, scope: ContextScopeArgs, files: Vec<PathBuf>, worktree: Option<PathBuf>, worker: Option<String>, worker_id: Option<String>, json: bool, fail: bool) -> Result<()> {
            let scope = scope.resolve()?;
            if files.is_empty() {
                bail!("pass at least one --file");
            }
            let exclude_worker = resolve_overlap_exclusion(store, scope, worker, worker_id)?;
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
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn ownership(store: &mut ContextStore, scope: ContextScopeArgs, json: bool) -> Result<()> {
            let scope = scope.resolve()?;
            if json {
                struct JsonOwnershipStream {
                    result: std::io::Result<()>,
                    open: bool,
                    in_globs: bool,
                }
                let written = store
                    .fold_ownership_stream(
                        scope,
                        JsonOwnershipStream {
                            result: Ok(()),
                            open: false,
                            in_globs: false,
                        },
                        |state, record| {
                            let JsonOwnershipStream {
                                result,
                                open,
                                in_globs,
                            } = state;
                            let result = result.and_then(|()| {
                                let stdout = std::io::stdout();
                                let mut out = stdout.lock();
                                if open {
                                    if in_globs {
                                        out.write_all(b"]")?;
                                    }
                                    out.write_all(b"}\n")?;
                                }
                                out.write_all(b"{\"worker\":")?;
                                serde_json::to_writer(&mut out, &record.worker)
                                    .map_err(std::io::Error::other)?;
                                out.write_all(b",\"label\":")?;
                                serde_json::to_writer(&mut out, &record.label)
                                    .map_err(std::io::Error::other)?;
                                out.write_all(b",\"worktree\":")?;
                                serde_json::to_writer(&mut out, &record.worktree)
                                    .map_err(std::io::Error::other)?;
                                if let Some(branch) = &record.branch {
                                    out.write_all(b",\"branch\":")?;
                                    serde_json::to_writer(&mut out, branch)
                                        .map_err(std::io::Error::other)?;
                                }
                                Ok(())
                            });
                            JsonOwnershipStream {
                                result,
                                open: true,
                                in_globs: false,
                            }
                        },
                        |state, glob| {
                            let JsonOwnershipStream {
                                result,
                                open,
                                in_globs,
                            } = state;
                            let result = result.and_then(|()| {
                                let stdout = std::io::stdout();
                                let mut out = stdout.lock();
                                if in_globs {
                                    out.write_all(b",")?;
                                } else {
                                    out.write_all(b",\"globs\":[")?;
                                }
                                serde_json::to_writer(&mut out, &glob)
                                    .map_err(std::io::Error::other)?;
                                out.flush()
                            });
                            JsonOwnershipStream {
                                result,
                                open,
                                in_globs: true,
                            }
                        },
                    )
                    .map_err(|error| eyre!("{error}"))?;
                if written.open {
                    written.result.and_then(|()| {
                        let stdout = std::io::stdout();
                        let mut out = stdout.lock();
                        if written.in_globs {
                            out.write_all(b"]")?;
                        }
                        out.write_all(b"}\n")?;
                        out.flush()
                    })?;
                } else {
                    written.result?;
                }
            } else {
                struct HumanOwnershipStream {
                    result: std::io::Result<()>,
                    open: bool,
                    first_glob: bool,
                }
                let written = store
                    .fold_ownership_stream(
                        scope,
                        HumanOwnershipStream {
                            result: Ok(()),
                            open: false,
                            first_glob: true,
                        },
                        |state, record| {
                            let HumanOwnershipStream { result, open, .. } = state;
                            let result = result.and_then(|()| {
                                let stdout = std::io::stdout();
                                let mut out = stdout.lock();
                                if open {
                                    out.write_all(b"\n")?;
                                }
                                write!(
                                    out,
                                    "{}\t{}\t",
                                    terminal_safe(&record.label.to_string()),
                                    terminal_safe(record.branch.as_deref().unwrap_or("-"))
                                )?;
                                out.flush()
                            });
                            HumanOwnershipStream {
                                result,
                                open: true,
                                first_glob: true,
                            }
                        },
                        |state, glob| {
                            let HumanOwnershipStream {
                                result,
                                open,
                                first_glob,
                            } = state;
                            let result = result.and_then(|()| {
                                let stdout = std::io::stdout();
                                let mut out = stdout.lock();
                                if !first_glob {
                                    out.write_all(b",")?;
                                }
                                write!(out, "{}", terminal_safe(glob))?;
                                out.flush()
                            });
                            HumanOwnershipStream {
                                result,
                                open,
                                first_glob: false,
                            }
                        },
                    )
                    .map_err(|error| eyre!("{error}"))?;
                if written.open {
                    written.result.and_then(|()| {
                        let stdout = std::io::stdout();
                        let mut out = stdout.lock();
                        out.write_all(b"\n")?;
                        out.flush()
                    })?;
                } else {
                    written.result?;
                }
            }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handoffs(store: &mut ContextStore, scope: ContextScopeArgs, json: bool, full: bool, limit: usize) -> Result<()> {
            let scope = scope.resolve()?;
            if limit == 0 {
                bail!("--limit must be at least 1");
            }
            if full {
                if json {
                    fn close_handoff_json(
                        out: &mut impl Write,
                        metadata: &HandoffStreamMetadata,
                        in_summary: bool,
                    ) -> std::io::Result<()> {
                        if in_summary {
                            out.write_all(b"\"")?;
                        }
                        if !metadata.changed_files.is_empty() {
                            out.write_all(b",\"changed_files\":")?;
                            serde_json::to_writer(&mut *out, &metadata.changed_files)
                                .map_err(std::io::Error::other)?;
                        }
                        if let Some(branch) = &metadata.branch {
                            out.write_all(b",\"branch\":")?;
                            serde_json::to_writer(&mut *out, branch)
                                .map_err(std::io::Error::other)?;
                        }
                        out.write_all(b",\"verification_status\":")?;
                        serde_json::to_writer(&mut *out, &metadata.verification_status)
                            .map_err(std::io::Error::other)?;
                        if !metadata.open_questions.is_empty() {
                            out.write_all(b",\"open_questions\":")?;
                            serde_json::to_writer(&mut *out, &metadata.open_questions)
                                .map_err(std::io::Error::other)?;
                        }
                        out.write_all(b",\"updated_at\":")?;
                        serde_json::to_writer(&mut *out, &metadata.updated_at)
                            .map_err(std::io::Error::other)?;
                        out.write_all(b"}")
                    }
                    struct HandoffListOutputState {
                        result: std::io::Result<()>,
                        open: bool,
                        in_summary: bool,
                        metadata: Option<HandoffStreamMetadata>,
                    }
                    let written = store
                        .fold_handoff_chunk_streams(
                            scope,
                            limit,
                            HandoffListOutputState {
                                result: Ok(()),
                                open: false,
                                in_summary: false,
                                metadata: None,
                            },
                            |state, metadata| {
                                let HandoffListOutputState {
                                    result,
                                    open,
                                    in_summary,
                                    metadata: previous_metadata,
                                } = state;
                                let result = result.and_then(|()| {
                                    let stdout = std::io::stdout();
                                    let mut out = stdout.lock();
                                    if open {
                                        let previous_metadata =
                                            previous_metadata.as_ref().ok_or_else(|| {
                                                std::io::Error::other("missing handoff metadata")
                                            })?;
                                        close_handoff_json(
                                            &mut out,
                                            previous_metadata,
                                            in_summary,
                                        )?;
                                        out.write_all(b"\n")?;
                                    }
                                    out.write_all(b"{\"worker\":")?;
                                    serde_json::to_writer(&mut out, &metadata.worker)
                                        .map_err(std::io::Error::other)?;
                                    out.write_all(b",\"summary\":\"")?;
                                    out.flush()
                                });
                                HandoffListOutputState {
                                    result,
                                    open: true,
                                    in_summary: true,
                                    metadata: Some(metadata.clone()),
                                }
                            },
                            |mut state, chunk| {
                                state.result = state.result.and_then(|()| {
                                    let stdout = std::io::stdout();
                                    let mut out = stdout.lock();
                                    let encoded = serde_json::to_string(chunk)
                                        .map_err(std::io::Error::other)?;
                                    out.write_all(&encoded.as_bytes()[1..encoded.len() - 1])?;
                                    out.flush()
                                });
                                state
                            },
                        )
                        .map_err(|error| eyre!("{error}"))?;
                    if written.open {
                        written.result.and_then(|()| {
                            let stdout = std::io::stdout();
                            let mut out = stdout.lock();
                            let metadata = written
                                .metadata
                                .as_ref()
                                .ok_or_else(|| std::io::Error::other("missing handoff metadata"))?;
                            close_handoff_json(&mut out, metadata, written.in_summary)?;
                            out.write_all(b"\n")?;
                            out.flush()
                        })?;
                    } else {
                        written.result?;
                    }
                } else {
                    struct HandoffHumanOutputState {
                        result: std::io::Result<()>,
                        open: bool,
                    }
                    let written = store
                        .fold_handoff_chunk_streams(
                            scope,
                            limit,
                            HandoffHumanOutputState {
                                result: Ok(()),
                                open: false,
                            },
                            |state, metadata| {
                                let result = state.result.and_then(|()| {
                                    let stdout = std::io::stdout();
                                    let mut out = stdout.lock();
                                    if state.open {
                                        out.write_all(b"\n")?;
                                    }
                                    write!(
                                        out,
                                        "{}\t{}\t",
                                        terminal_safe(&metadata.worker.to_string()),
                                        verification_status_name(metadata.verification_status)
                                    )?;
                                    out.flush()
                                });
                                HandoffHumanOutputState { result, open: true }
                            },
                            |mut state, chunk| {
                                state.result = state.result.and_then(|()| {
                                    let stdout = std::io::stdout();
                                    let mut out = stdout.lock();
                                    out.write_all(terminal_safe(chunk).as_bytes())?;
                                    out.flush()
                                });
                                state
                            },
                        )
                        .map_err(|error| eyre!("{error}"))?;
                    if written.open {
                        written.result.and_then(|()| {
                            let stdout = std::io::stdout();
                            let mut out = stdout.lock();
                            out.write_all(b"\n")?;
                            out.flush()
                        })?;
                    } else {
                        written.result?;
                    }
                }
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


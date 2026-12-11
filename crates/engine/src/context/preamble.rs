#![allow(unused_imports)]
use super::migrate::migrate_context_schema;
use super::*;
use hl_core::{
    ContextEntry, ContextScope, ContextUpdate, ContextUpdateKind, HandoffRecord, OwnershipRecord,
    RunBrief, SharedContext, SharedText, VerificationStatus, WorkerId, WorkerLabel,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

impl ContextStore {
    pub fn render_preamble(&self, scope: ContextScope, max_bytes: usize) -> Result<String> {
        let mut output = String::with_capacity(max_bytes.min(4096));
        push_bounded(&mut output, "# Shared context\n", max_bytes);
        push_bounded(&mut output, &format!("Scope: {scope}\n"), max_bytes);
        if let Some(brief) = self.brief(scope)? {
            push_bounded(
                &mut output,
                &format!("Goal: {}\n", inline_text(&brief.goal)),
                max_bytes,
            );
            if !brief.constraints.is_empty() {
                push_bounded(&mut output, "Constraints:\n", max_bytes);
                for constraint in &brief.constraints {
                    push_bounded(
                        &mut output,
                        &format!("- {}\n", inline_text(constraint)),
                        max_bytes,
                    );
                }
            }
            if !brief.verification_commands.is_empty() {
                push_bounded(&mut output, "Verification commands:\n", max_bytes);
                for command in &brief.verification_commands {
                    push_bounded(
                        &mut output,
                        &format!("- {}\n", inline_text(command)),
                        max_bytes,
                    );
                }
            }
        }
        let ownership = self.ownership(scope)?;
        if !ownership.is_empty() {
            push_bounded(&mut output, "Owned paths:\n", max_bytes);
            for record in &ownership {
                push_bounded(
                    &mut output,
                    &format!(
                        "- {}: {}\n",
                        inline_text(&record.label.0),
                        record
                            .globs
                            .iter()
                            .map(|glob| inline_text(glob))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    max_bytes,
                );
            }
        }
        let handoffs = self.handoff_previews(scope, PREAMBLE_HANDOFF_LIMIT)?;
        if !handoffs.is_empty() {
            push_bounded(&mut output, "Recent handoffs:\n", max_bytes);
            for (worker, status, summary) in handoffs {
                push_bounded(
                    &mut output,
                    &format!(
                        "- {} [{}]: {}\n",
                        inline_text(&worker),
                        status_name(status),
                        inline_text(&summary)
                    ),
                    max_bytes,
                );
            }
        }
        let scope_selection = match scope {
            ContextScope::Run(run) => format!("--run {run}"),
            ContextScope::Project(project) => format!("--project {project}"),
        };
        push_bounded(
            &mut output,
            &format!(
                "Context keys (fetch values on demand with `hyperlattice context get <key> {scope_selection}`):\n"
            ),
            max_bytes,
        );
        let mut statement = self
            .connection
            .prepare_cached("SELECT key, version FROM entries WHERE scope = ?1 ORDER BY key")?;
        let mut rows = statement.query(params![scope.storage_key()])?;
        while output.len() < max_bytes {
            let Some(row) = rows.next()? else {
                break;
            };
            let key = row.get_ref(0)?.as_str()?;
            let version = row.get_ref(1)?.as_i64()?;
            push_bounded(&mut output, &format!("- {key} (v{version})\n"), max_bytes);
        }
        Ok(output)
    }
}

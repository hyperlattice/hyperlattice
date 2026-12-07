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
        let brief_preview = if max_bytes <= BRIEF_PREAMBLE_PREVIEW_BYTES {
            self.connection
                .prepare_cached(
                    "SELECT preamble_preview FROM briefs INDEXED BY briefs_scope_preamble WHERE scope = ?1",
                )?
                .query_row(params![scope.storage_key()], |row| {
                    row.get::<_, String>(0)
                })
                .optional()?
        } else {
            None
        };
        if let Some(brief_preview) = brief_preview {
            push_bounded(&mut output, &brief_preview, max_bytes);
        } else if let Some(goal) = self
            .connection
            .prepare_cached("SELECT goal FROM briefs WHERE scope = ?1")?
            .query_row(params![scope.storage_key()], |row| row.get::<_, String>(0))
            .optional()?
        {
            push_bounded(&mut output, "Goal: ", max_bytes);
            push_bounded(&mut output, &goal, max_bytes);
            push_bounded(&mut output, "\n", max_bytes);
            push_streamed_brief_section(
                &self.connection,
                &scope.storage_key(),
                "constraint",
                &mut output,
                "Constraints:\n",
                max_bytes,
            )?;
            push_streamed_brief_section(
                &self.connection,
                &scope.storage_key(),
                "verification",
                &mut output,
                "Verification commands:\n",
                max_bytes,
            )?;
        }
        let mut ownership_statement = self.connection.prepare_cached(
            "SELECT worker_label, owned_globs_preview FROM ownership WHERE scope = ?1 ORDER BY worker",
        )?;
        let mut ownership_rows = ownership_statement.query(params![scope.storage_key()])?;
        let mut wrote_ownership = false;
        while output.len() < max_bytes {
            let Some(row) = ownership_rows.next()? else {
                break;
            };
            if !wrote_ownership {
                push_bounded(&mut output, "Owned paths:\n", max_bytes);
                wrote_ownership = true;
            }
            let worker = row.get_ref(0)?.as_str()?;
            let globs = row.get_ref(1)?.as_str()?;
            push_bounded(&mut output, &format!("- {worker}: {globs}\n"), max_bytes);
        }
        let handoffs = self.handoff_previews(scope, PREAMBLE_HANDOFF_LIMIT)?;
        if !handoffs.is_empty() {
            push_bounded(&mut output, "Recent handoffs:\n", max_bytes);
            for handoff in handoffs {
                push_bounded(
                    &mut output,
                    &format!(
                        "- {} [{}]: {}\n",
                        handoff.label,
                        status_name(handoff.verification_status),
                        handoff.summary_preview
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

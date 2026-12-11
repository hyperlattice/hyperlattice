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
        let mut output = BoundedOutput::new(max_bytes);
        output.push("# Shared context\n");
        output.push(&format!("Scope: {scope}\n"));
        let use_previews = max_bytes <= PREAMBLE_PROJECTION_PREVIEW_BYTES;
        if output.is_open() {
            if use_previews {
                if let Some(brief) = self.preamble_brief(scope)? {
                    output.push(&format!("Goal: {}\n", brief.goal));
                    if !brief.constraints.is_empty() {
                        output.push("Constraints:\n");
                        output.push(&brief.constraints);
                    }
                    if !brief.verification_commands.is_empty() {
                        output.push("Verification commands:\n");
                        output.push(&brief.verification_commands);
                    }
                }
            } else {
                self.render_full_brief(scope, &mut output)?;
            }
        }
        if use_previews {
            let mut statement = self.connection.prepare_cached(
                "SELECT worker_label, owned_globs_preview_json
                 FROM ownership INDEXED BY ownership_scope_preamble
                 WHERE scope = ?1
                 ORDER BY worker",
            )?;
            let mut rows = statement.query(params![scope.storage_key()])?;
            let mut wrote_ownership_header = false;
            while output.is_open() {
                let Some(row) = rows.next()? else {
                    break;
                };
                let worker = sanitize_preamble_text(&row.get::<_, String>(0)?);
                let globs = row.get::<_, String>(1)?;
                if !wrote_ownership_header {
                    output.push("Owned paths:\n");
                    wrote_ownership_header = true;
                }
                output.push(&format!("- {worker}: {globs}\n"));
            }
        } else {
            let mut statement = self.connection.prepare_cached(
                "SELECT worker_label, owned_globs_json
                 FROM ownership
                 WHERE scope = ?1
                 ORDER BY worker",
            )?;
            let mut rows = statement.query(params![scope.storage_key()])?;
            let mut wrote_ownership_header = false;
            while output.is_open() {
                let Some(row) = rows.next()? else {
                    break;
                };
                let worker = sanitize_preamble_text(&row.get::<_, String>(0)?);
                let globs_json = row.get::<_, String>(1)?;
                let globs: Vec<String> = serde_json::from_str(&globs_json)?;
                if !wrote_ownership_header {
                    output.push("Owned paths:\n");
                    wrote_ownership_header = true;
                }
                output.push(&format!("- {worker}: "));
                for (index, glob) in globs.iter().enumerate() {
                    if index != 0 {
                        output.push(", ");
                    }
                    output.push(&sanitize_preamble_text(glob));
                }
                output.push("\n");
            }
        }
        if output.is_open() {
            let handoffs = self.handoff_previews(scope, PREAMBLE_HANDOFF_LIMIT)?;
            if !handoffs.is_empty() {
                output.push("Recent handoffs:\n");
                for handoff in handoffs {
                    output.push(&format!(
                        "- {} [{}]: {}\n",
                        sanitize_preamble_text(&handoff.label.to_string()),
                        status_name(handoff.verification_status),
                        handoff.summary_preview
                    ));
                }
            }
        }
        if output.is_open() {
            let scope_selection = match scope {
                ContextScope::Run(run) => format!("--run {run}"),
                ContextScope::Project(project) => format!("--project {project}"),
            };
            output.push(&format!(
                "Context keys (fetch values on demand with `hyperlattice context get <key> {scope_selection}`):\n"
            ));
            let mut statement = self
                .connection
                .prepare_cached("SELECT key, version FROM entries WHERE scope = ?1 ORDER BY key")?;
            let mut rows = statement.query(params![scope.storage_key()])?;
            while output.is_open() {
                let Some(row) = rows.next()? else {
                    break;
                };
                let key = row.get_ref(0)?.as_str()?;
                let version = row.get_ref(1)?.as_i64()?;
                output.push(&format!("- {key} (v{version})\n"));
            }
        }
        Ok(output.finish())
    }
}

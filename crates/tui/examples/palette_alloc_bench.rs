use chrono::{Duration, Utc};
use hl_core::{Project, ProjectId, SessionId, SessionMeta};
use hyperlattice::testing::{booted, press, render, type_text};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use std::alloc::System;
use std::path::PathBuf;

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

fn digest(text: &str) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn main() {
    let mut state = booted(120, 40);
    let account = state.model.accounts[0].id;
    let now = Utc::now();
    state
        .model
        .apply(hl_core::EngineEvent::Snapshot(hl_core::Snapshot {
            accounts: state.model.accounts.clone(),
            projects: (0..100)
                .map(|i| Project {
                    id: ProjectId::from_u128(i + 1),
                    root: PathBuf::from(format!("/project-{i}")),
                    name: format!("project-{i}"),
                })
                .collect(),
            sessions: (0..10_000u128)
                .map(|i| SessionMeta {
                    id: SessionId::from_u128(i + 10_000),
                    account,
                    project: ProjectId::from_u128(i % 100 + 1),
                    title: format!("session-{i}"),
                    cwd: PathBuf::from("/tmp"),
                    branch: None,
                    updated_at: now - Duration::minutes((i % 100000) as i64),
                    archived: false,
                    worktree: false,
                    parent: None,
                })
                .collect(),
            usage: state.model.usage.clone().into_iter().collect(),
            capabilities: state.model.capabilities.clone().into_iter().collect(),
            turn_queues: Vec::new(),
            workspace: state.model.workspace,
        }));
    for query in ["", "zzz-no-match", "session", "session-9999"] {
        state.palette = Default::default();
        press(&mut state, "ctrl+p");
        if !query.is_empty() {
            type_text(&mut state, query);
        }
        let region = Region::new(GLOBAL);
        let screen = render(&state);
        let stats = region.change();
        println!(
            "query={query:?} len={} digest={:016x} allocations={} reallocations={} bytes_allocated={}",
            screen.len(),
            digest(&screen),
            stats.allocations,
            stats.reallocations,
            stats.bytes_allocated
        );
    }
}

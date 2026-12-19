use chrono::Duration;
use hl_core::{Project, ProjectId, SessionId, SessionMeta};
use hyperlattice::testing::{booted, now as fixture_now, press, render, snooze_sessions};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::time::Instant;

fn build_state(snoozed: usize) -> (hyperlattice::app::AppState, Vec<SessionMeta>) {
    let mut state = booted(120, 40);
    press(&mut state, "ctrl+b");
    let account = state.model.accounts[0].id;
    let now = fixture_now();
    let projects = (0..1000)
        .map(|i| Project {
            id: ProjectId::from_u128(i + 1),
            root: PathBuf::from(format!("/project-{i}")),
            name: format!("project-{i}"),
        })
        .collect();
    let sessions: Vec<SessionMeta> = (0..10_000u128)
        .map(|i| SessionMeta {
            id: SessionId::from_u128(i + 10_000),
            account,
            project: ProjectId::from_u128(i % 1000 + 1),
            title: format!("session-{i}"),
            cwd: PathBuf::from("/tmp"),
            branch: None,
            updated_at: now - Duration::minutes((i % 100000) as i64),
            archived: false,
            worktree: false,
            parent: None,
        })
        .collect();
    state
        .model
        .apply(hl_core::EngineEvent::Snapshot(hl_core::Snapshot {
            accounts: state.model.accounts.clone(),
            projects,
            sessions: sessions.clone(),
            usage: state.model.usage.clone().into_iter().collect(),
            capabilities: state.model.capabilities.clone().into_iter().collect(),
            turn_queues: Vec::new(),
            workspace: state.model.workspace,
            configs: Vec::new(),
            archive_order: Vec::new(),
        }));
    snooze_sessions(
        &mut state,
        sessions.iter().take(snoozed).map(|session| session.id),
    );
    (state, sessions)
}

fn measure(iterations: usize, snoozed: usize) {
    let (mut state, sessions) = build_state(snoozed);
    let now = fixture_now();
    let _ = render(&state);
    let start = Instant::now();
    let mut best = f64::INFINITY;
    for i in 0..iterations {
        let frame = Instant::now();
        let mut session = sessions[snoozed + (i * 7919) % (sessions.len() - snoozed)].clone();
        session.updated_at = now + Duration::seconds(i as i64 + 1);
        state
            .model
            .apply(hl_core::EngineEvent::SessionUpserted(session));
        let _ = render(&state);
        best = best.min(frame.elapsed().as_secs_f64());
    }
    let elapsed = start.elapsed();
    let screen = render(&state);
    let mut hasher = DefaultHasher::new();
    screen.hash(&mut hasher);
    println!(
        "snoozed={snoozed} sidebar_sessions=10000 projects=1000 iterations={iterations} total_ms={:.3} avg_ms={:.3} best_ms={:.3} output_hash={:x}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1000.0 / (iterations as f64),
        best * 1000.0,
        hasher.finish()
    );
}

fn main() {
    let iterations = std::env::args()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(100);
    let snoozed = std::env::args()
        .nth(2)
        .and_then(|v| v.parse().ok())
        .unwrap_or(1_000);
    let only = std::env::args().nth(3).unwrap_or_else(|| "all".into());
    if only == "all" || only == "zero" {
        measure(iterations, 0);
    }
    if only == "all" || only == "snoozed" {
        measure(iterations, snoozed);
    }
}

use chrono::{Duration, Utc};
use hl_core::{Project, ProjectId, SessionId, SessionMeta};
use hyperlattice::app::AppState;
use hyperlattice::testing::{booted, press, render, type_text};
use std::path::PathBuf;
use std::time::Instant;

fn seeded() -> AppState {
    let mut state = booted(120, 40);
    let account = state.model.accounts[0].id;
    let now = Utc::now();
    let projects = (0..100)
        .map(|i| Project {
            id: ProjectId::from_u128(i + 1),
            root: PathBuf::from(format!("/project-{i}")),
            name: format!("project-{i}"),
        })
        .collect();
    let sessions = (0..10_000u128)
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
        .collect();
    state
        .model
        .apply(hl_core::EngineEvent::Snapshot(hl_core::Snapshot {
            accounts: state.model.accounts.clone(),
            projects,
            sessions,
            usage: state.model.usage.clone().into_iter().collect(),
            capabilities: state.model.capabilities.clone().into_iter().collect(),
            workspace: state.model.workspace,
        }));
    state
}

fn measure(query: &str) -> f64 {
    let iterations = 20;
    let mut state = seeded();
    type_text(&mut state, "/resume");
    press(&mut state, "enter");
    if !query.is_empty() {
        type_text(&mut state, query);
    }
    for _ in 0..5 {
        let _ = render(&state);
    }
    let start = Instant::now();
    for _ in 0..iterations {
        let _ = render(&state);
    }
    start.elapsed().as_secs_f64() * 1000.0 / (iterations as f64)
}

fn measure_typing(query: &str) -> (f64, f64) {
    let iterations = 20;
    let mut typing = 0.0;
    let mut erasing = 0.0;
    for _ in 0..iterations {
        let mut state = seeded();
        type_text(&mut state, "/resume");
        press(&mut state, "enter");
        let start = Instant::now();
        type_text(&mut state, query);
        typing += start.elapsed().as_secs_f64() * 1000.0;
        let start = Instant::now();
        for _ in query.chars() {
            press(&mut state, "backspace");
        }
        erasing += start.elapsed().as_secs_f64() * 1000.0;
    }
    (typing / (iterations as f64), erasing / (iterations as f64))
}

fn main() {
    for query in ["", "9999"] {
        let mut samples: Vec<f64> = (0..5).map(|_| measure(query)).collect();
        samples.sort_by(f64::total_cmp);
        println!("query={query:?} median_ms={:.3}", samples[2]);
    }
    for query in ["session-9999", "SESSION-12"] {
        let (mut typing, mut erasing): (Vec<f64>, Vec<f64>) =
            (0..5).map(|_| measure_typing(query)).unzip();
        typing.sort_by(f64::total_cmp);
        erasing.sort_by(f64::total_cmp);
        println!(
            "query={query:?} type_ms={:.3} erase_ms={:.3}",
            typing[2], erasing[2]
        );
    }
}

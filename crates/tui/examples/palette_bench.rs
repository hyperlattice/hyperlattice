use chrono::{Duration, Utc};
use hl_core::{Project, ProjectId, SessionId, SessionMeta};
use hyperlattice::testing::{booted, press, render, type_text};
use std::path::PathBuf;
use std::time::Instant;

fn main() {
    let iterations = 20;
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
    for query in ["", "zzz-no-match", "session"] {
        state.palette = Default::default();
        press(&mut state, "ctrl+p");
        if !query.is_empty() {
            type_text(&mut state, query);
        }
        let first_start = Instant::now();
        let _ = render(&state);
        let first = first_start.elapsed();
        let start = Instant::now();
        for _ in 0..iterations {
            let _ = render(&state);
        }
        let elapsed = start.elapsed();
        println!(
            "query={query:?} first_ms={:.3} warm_avg_ms={:.3}",
            first.as_secs_f64() * 1000.0,
            elapsed.as_secs_f64() * 1000.0 / (iterations as f64)
        );
    }
    state.palette = Default::default();
    press(&mut state, "ctrl+p");
    let _ = render(&state);
    press(&mut state, "esc");
    press(&mut state, "ctrl+p");
    let reopen_start = Instant::now();
    let _ = render(&state);
    println!(
        "reopen_ms={:.3}",
        reopen_start.elapsed().as_secs_f64() * 1000.0
    );

    for query in ["session", "session-9999"] {
        let repetitions = 20;
        let mut typing = 0.0;
        let mut keystrokes = 0;
        for _ in 0..repetitions {
            state.palette = Default::default();
            press(&mut state, "ctrl+p");
            for c in query.chars() {
                type_text(&mut state, &c.to_string());
                let start = Instant::now();
                let _ = render(&state);
                typing += start.elapsed().as_secs_f64();
                keystrokes += 1;
            }
        }
        println!(
            "typing={query} keystrokes={keystrokes} total_ms={:.3} avg_ms={:.3}",
            typing * 1000.0,
            typing * 1000.0 / keystrokes as f64
        );
    }
    let unicode_sessions = (0..10_000u128)
        .map(|i| SessionMeta {
            id: SessionId::from_u128(i + 20_000),
            account,
            project: ProjectId::from_u128(i % 100 + 1),
            title: format!("Cafe\u{0301}teria-{i}"),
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
            projects: Vec::new(),
            sessions: unicode_sessions,
            usage: state.model.usage.clone().into_iter().collect(),
            capabilities: state.model.capabilities.clone().into_iter().collect(),
            workspace: state.model.workspace,
        }));
    for query in ["cafe", "cafeteria", "café", "Cafe\u{0301}"] {
        state.palette = Default::default();
        press(&mut state, "ctrl+p");
        type_text(&mut state, query);
        let first_start = Instant::now();
        let _ = render(&state);
        let first = first_start.elapsed();
        let start = Instant::now();
        for _ in 0..iterations {
            let _ = render(&state);
        }
        let elapsed = start.elapsed();
        println!(
            "unicode_query={query:?} first_ms={:.3} warm_avg_ms={:.3}",
            first.as_secs_f64() * 1000.0,
            elapsed.as_secs_f64() * 1000.0 / (iterations as f64)
        );
    }
}

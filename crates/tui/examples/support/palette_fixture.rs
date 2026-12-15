use chrono::{Duration, Utc};
use hl_core::{Project, ProjectId, SessionId, SessionMeta};
use hyperlattice::app::AppState;
use std::path::PathBuf;

pub fn apply(state: &mut AppState, sessions: usize) {
    let account = state.model.accounts[0].id;
    let now = Utc::now();
    let projects = (0..100u128)
        .map(|i| Project {
            id: ProjectId::from_u128(i + 1),
            root: PathBuf::from(format!("/project-{i}")),
            name: format!("project-{i}"),
        })
        .collect();
    let sessions = (0..sessions as u128)
        .map(|i| SessionMeta {
            id: SessionId::from_u128(i + 10_000),
            account,
            project: ProjectId::from_u128(i % 100 + 1),
            title: title(i),
            cwd: PathBuf::from("/tmp"),
            branch: None,
            updated_at: now - Duration::minutes((i % 100_000) as i64),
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
            turn_queues: Vec::new(),
            workspace: state.model.workspace,
            configs: Vec::new(),
            archive_order: Vec::new(),
        }));
}

fn title(index: u128) -> String {
    match index % 997 {
        0 => "fix login retries".into(),
        1 => "refactor database indexes".into(),
        2 => "proxy settings worker 12".into(),
        3 => "quality xylophone 9".into(),
        4 => "frontend experiment login".into(),
        5 => "database rollback worker".into(),
        _ => {
            const WORDS: &[&str] = &[
                "alpha", "bravo", "cache", "daemon", "editor", "flux", "graph", "harbor", "index",
                "journal", "kernel", "latency", "matrix", "node", "oracle", "parser", "queue",
                "render", "search", "terminal", "unity", "vector", "worker", "xenon", "yarrow",
                "zephyr",
            ];
            format!(
                "{}-{}-{}",
                WORDS[(index as usize * 7 + 3) % WORDS.len()],
                WORDS[(index as usize * 11 + 5) % WORDS.len()],
                index % 89
            )
        }
    }
}

use chrono::Utc;
use hl_core::{
    AccountId, AgentEvent, PermissionKind, PermissionOption, ProjectId, RequestId, SessionId,
    SessionMeta, SessionStatus,
};
use hyperlattice::testing::booted;
use std::hint::black_box;
use std::path::PathBuf;
use std::time::Instant;

fn main() {
    let iterations = std::env::args()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(1000);
    let mut state = booted(120, 40);
    let model = &mut state.model;
    let sessions = (0..10_000u128)
        .map(|i| SessionMeta {
            id: SessionId::from_u128(i + 1),
            account: AccountId::from_u128(1),
            project: ProjectId::from_u128(1),
            title: format!("session-{i}"),
            cwd: PathBuf::from("/tmp"),
            branch: None,
            updated_at: Utc::now(),
            archived: false,
            worktree: false,
            parent: None,
        })
        .collect();
    model.apply(hl_core::EngineEvent::Snapshot(hl_core::Snapshot {
        accounts: Vec::new(),
        projects: Vec::new(),
        sessions,
        usage: Vec::new(),
        capabilities: Vec::new(),
        workspace: None,
    }));
    let session_ids: Vec<_> = model.sessions().map(|session| session.id).collect();
    for (index, session) in session_ids.iter().copied().enumerate() {
        let status = match index % 20 {
            0 => SessionStatus::WaitingPermission,
            1 => SessionStatus::Failed,
            2..=4 => SessionStatus::Running,
            _ => SessionStatus::Idle,
        };
        model.apply(hl_core::EngineEvent::SessionStatus { session, status });
        if index % 20 == 0 {
            model.apply(hl_core::EngineEvent::Agent {
                session,
                event: AgentEvent::PermissionRequest {
                    id: RequestId::new(format!("request-{index}")),
                    tool_call: None,
                    title: "benchmark permission".into(),
                    options: vec![PermissionOption {
                        id: "allow".into(),
                        label: "Allow".into(),
                        kind: PermissionKind::AllowOnce,
                    }],
                },
            });
        } else if index % 5 == 0 {
            model.apply(hl_core::EngineEvent::Agent {
                session,
                event: AgentEvent::UserMessage("benchmark unread message".into()),
            });
        }
    }
    let mut old_total = 0.0;
    let mut new_total = 0.0;
    for _ in 0..iterations {
        let start = Instant::now();
        black_box({
            let mut candidates = std::collections::HashSet::new();
            candidates.extend(model.attention_pending.iter().copied());
            candidates.extend(model.unread.iter().copied());
            candidates.extend(model.status.iter().filter_map(|(&session, status)| {
                matches!(
                    status,
                    SessionStatus::WaitingPermission | SessionStatus::Failed
                )
                .then_some(session)
            }));
            candidates
                .into_iter()
                .filter(|&session| {
                    model.session(session).is_some_and(|meta| {
                        !meta.archived
                            && Some(session) != model.active
                            && model.attention(session).is_some()
                    })
                })
                .count()
        });
        old_total += start.elapsed().as_secs_f64();
        let start = Instant::now();
        black_box(model.attention_count());
        new_total += start.elapsed().as_secs_f64();
    }
    println!(
        "iterations={iterations} old_avg_us={:.3} new_avg_us={:.3} ratio={:.3}",
        old_total * 1e6 / iterations as f64,
        new_total * 1e6 / iterations as f64,
        new_total / old_total,
    );
}

use hl_core::{
    AgentEvent, AgentQuestion, EngineCommand, EngineEvent, PermissionKind, PermissionOption,
    QuestionAnswers, QuestionOption, RequestId, SessionId, StopReason,
};
use hl_engine::EngineHandle;
use hl_engine::remote::{
    RemoteClientOptions, RequestResolver, connect_remote, serve_remote_engine,
};
use stats_alloc::{INSTRUMENTED_SYSTEM, Stats};
use std::sync::RwLock;
use std::time::Instant;

#[global_allocator]
static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> = &INSTRUMENTED_SYSTEM;

fn permission_event(index: usize) -> EngineEvent {
    EngineEvent::Agent {
        session: SessionId::from_u128((index % 64) as u128 + 1),
        event: AgentEvent::PermissionRequest {
            id: RequestId::new(format!("bench-permission-{index}")),
            tool_call: None,
            title: "Run the project verification command".into(),
            detail: Some("cargo test --workspace".into()),
            options: vec![
                PermissionOption {
                    id: "allow-once".into(),
                    label: "Allow once".into(),
                    kind: PermissionKind::AllowOnce,
                },
                PermissionOption {
                    id: "allow-always".into(),
                    label: "Always allow".into(),
                    kind: PermissionKind::AllowAlways,
                },
                PermissionOption {
                    id: "reject-once".into(),
                    label: "Reject".into(),
                    kind: PermissionKind::RejectOnce,
                },
            ],
        },
    }
}

fn question_event(index: usize) -> EngineEvent {
    EngineEvent::Agent {
        session: SessionId::from_u128((index % 64) as u128 + 1),
        event: AgentEvent::QuestionRequest {
            id: RequestId::new(format!("bench-question-{index}")),
            title: "Choose the migration strategy".into(),
            questions: vec![
                AgentQuestion {
                    header: "Strategy".into(),
                    question: "Which rollout strategy should the agent use?".into(),
                    options: vec![
                        QuestionOption {
                            label: "Incremental".into(),
                            description: "Migrate one module at a time".into(),
                        },
                        QuestionOption {
                            label: "Big bang".into(),
                            description: "Migrate everything together".into(),
                        },
                    ],
                    multi_select: false,
                },
                AgentQuestion {
                    header: "Verification".into(),
                    question: "How much verification should run before commit?".into(),
                    options: vec![QuestionOption {
                        label: "Workspace tests".into(),
                        description: "Run the complete workspace suite".into(),
                    }],
                    multi_select: false,
                },
            ],
        },
    }
}

fn question_answers() -> Vec<(String, String)> {
    vec![
        ("Strategy".into(), "Incremental".into()),
        ("Verification".into(), "Workspace tests".into()),
    ]
}

fn live_bytes(stats: Stats) -> isize {
    stats.bytes_allocated as isize - stats.bytes_deallocated as isize + stats.bytes_reallocated
}

fn measure_live(kind: &str, entries: usize, permission: bool) {
    let mut resolver = RequestResolver::default();
    let before = live_bytes(GLOBAL.stats());
    for index in 0..entries {
        let event = if permission {
            permission_event(index)
        } else {
            question_event(index)
        };
        resolver.track_event(&event);
    }
    let after = live_bytes(GLOBAL.stats());
    assert_eq!(resolver.pending_len(), entries);
    let live = after - before;
    println!(
        "{kind}_pending entries={entries} live_bytes={live} bytes_per_entry={:.2}",
        live as f64 / entries as f64
    );
}

fn resolution_event(index: usize, permission: bool) -> EngineEvent {
    let session = SessionId::from_u128((index % 64) as u128 + 1);
    if permission {
        EngineEvent::Agent {
            session,
            event: AgentEvent::PermissionResolved {
                id: RequestId::new(format!("bench-permission-{index}")),
                option: "allow-once".into(),
            },
        }
    } else {
        EngineEvent::Agent {
            session,
            event: AgentEvent::QuestionResolved {
                id: RequestId::new(format!("bench-question-{index}")),
                answers: question_answers().into(),
            },
        }
    }
}

fn measure_resolved_live(kind: &str, entries: usize, permission: bool) {
    let mut resolver = RequestResolver::default();
    let before = live_bytes(GLOBAL.stats());
    for index in 0..entries {
        let event = if permission {
            permission_event(index)
        } else {
            question_event(index)
        };
        resolver.track_event(&event);
        let request = if permission {
            RequestId::new(format!("bench-permission-{index}"))
        } else {
            RequestId::new(format!("bench-question-{index}"))
        };
        let session = SessionId::from_u128((index % 64) as u128 + 1);
        let accepted = if permission {
            resolver.accept_permission_response(session, &request, "allow-once")
        } else {
            resolver.accept_question_response(session, &request, &question_answers())
        };
        assert!(accepted);
        assert!(resolver.track_event(&resolution_event(index, permission)));
    }
    let after = live_bytes(GLOBAL.stats());
    assert_eq!(resolver.pending_len(), 0);
    let live = after - before;
    println!(
        "{kind}_resolved_retained entries={entries} live_bytes={live} bytes_per_entry={:.2}",
        live as f64 / entries as f64
    );
}

fn measure_resolution_sharing() {
    for (scenario, questions, answer_bytes) in [
        ("single-short", 1, 16),
        ("single-typical", 1, 80),
        ("wide-typical", 8, 80),
        ("wide-large", 8, 1024),
    ] {
        let shared_answers: QuestionAnswers = (0..questions)
            .map(|index| {
                (
                    format!("Question {index}"),
                    format!("answer {index} {}", "x".repeat(answer_bytes)),
                )
            })
            .collect::<Vec<_>>()
            .into();
        let request = RequestId::new(format!("bench-resolution-{scenario}"));
        let legacy_request = request.to_string();
        let legacy_answers = shared_answers.to_vec();
        const CLONES: usize = 1024;

        let mut shared_clones = Vec::with_capacity(CLONES);
        let before = live_bytes(GLOBAL.stats());
        let started = Instant::now();
        for _ in 0..CLONES {
            shared_clones.push((request.clone(), shared_answers.clone()));
        }
        let shared_ns = started.elapsed().as_nanos();
        let shared_live = live_bytes(GLOBAL.stats()) - before;
        drop(shared_clones);

        let mut deep_clones = Vec::with_capacity(CLONES);
        let before = live_bytes(GLOBAL.stats());
        let started = Instant::now();
        for _ in 0..CLONES {
            deep_clones.push((legacy_request.clone(), legacy_answers.clone()));
        }
        let deep_ns = started.elapsed().as_nanos();
        let deep_live = live_bytes(GLOBAL.stats()) - before;
        drop(deep_clones);

        println!(
            "resolution_clone scenario={scenario} clones={CLONES} shared_avg_ns={:.1} deep_avg_ns={:.1} speedup={:.2} shared_live_bytes_per_clone={:.2} deep_live_bytes_per_clone={:.2}",
            shared_ns as f64 / CLONES as f64,
            deep_ns as f64 / CLONES as f64,
            deep_ns as f64 / shared_ns.max(1) as f64,
            shared_live as f64 / CLONES as f64,
            deep_live as f64 / CLONES as f64,
        );
    }
}

fn measure_ops(kind: &str, rounds: usize, permission: bool) {
    let resolver = RwLock::new(RequestResolver::default());
    let mut track_time = 0_u128;
    let mut accept_time = 0_u128;
    let mut track_alloc = 0_usize;
    let mut accept_alloc = 0_usize;
    let mut resolution_time = 0_u128;
    let mut duplicate_time = 0_u128;
    let mut resolution_alloc = 0_usize;
    let mut duplicate_alloc = 0_usize;
    for index in 0..rounds {
        let event = if permission {
            permission_event(index)
        } else {
            question_event(index)
        };
        let before = GLOBAL.stats();
        let started = Instant::now();
        resolver.write().unwrap().track_event(&event);
        track_time += started.elapsed().as_nanos();
        let after = GLOBAL.stats();
        track_alloc += after.bytes_allocated - before.bytes_allocated;

        let request = if permission {
            RequestId::new(format!("bench-permission-{index}"))
        } else {
            RequestId::new(format!("bench-question-{index}"))
        };
        let answers = question_answers();
        let before = GLOBAL.stats();
        let started = Instant::now();
        let accepted = if permission {
            resolver.write().unwrap().accept_permission_response(
                SessionId::from_u128((index % 64) as u128 + 1),
                &request,
                "allow-once",
            )
        } else {
            resolver.write().unwrap().accept_question_response(
                SessionId::from_u128((index % 64) as u128 + 1),
                &request,
                &answers,
            )
        };
        accept_time += started.elapsed().as_nanos();
        let after = GLOBAL.stats();
        accept_alloc += after.bytes_allocated - before.bytes_allocated;
        assert!(accepted);

        let resolution = resolution_event(index, permission);
        let before = GLOBAL.stats();
        let started = Instant::now();
        assert!(resolver.write().unwrap().track_event(&resolution));
        resolution_time += started.elapsed().as_nanos();
        let after = GLOBAL.stats();
        resolution_alloc += after.bytes_allocated - before.bytes_allocated;

        let before = GLOBAL.stats();
        let started = Instant::now();
        assert!(!resolver.write().unwrap().track_event(&resolution));
        duplicate_time += started.elapsed().as_nanos();
        let after = GLOBAL.stats();
        duplicate_alloc += after.bytes_allocated - before.bytes_allocated;

        resolver.write().unwrap().track_event(&EngineEvent::Agent {
            session: SessionId::from_u128((index % 64) as u128 + 1),
            event: AgentEvent::TurnEnded(StopReason::EndTurn),
        });
    }
    println!(
        "{kind}_track rounds={rounds} avg_ns={:.1} alloc_bytes_per_op={:.2}",
        track_time as f64 / rounds as f64,
        track_alloc as f64 / rounds as f64
    );
    println!(
        "{kind}_accept rounds={rounds} avg_ns={:.1} alloc_bytes_per_op={:.2}",
        accept_time as f64 / rounds as f64,
        accept_alloc as f64 / rounds as f64
    );
    println!(
        "{kind}_resolution rounds={rounds} avg_ns={:.1} alloc_bytes_per_op={:.2}",
        resolution_time as f64 / rounds as f64,
        resolution_alloc as f64 / rounds as f64
    );
    println!(
        "{kind}_duplicate_resolution rounds={rounds} avg_ns={:.1} alloc_bytes_per_op={:.2}",
        duplicate_time as f64 / rounds as f64,
        duplicate_alloc as f64 / rounds as f64
    );
}

fn percentile(sorted: &[u128], percentile: usize) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let index = (sorted.len() - 1) * percentile / 100;
    sorted[index] as f64 / 1000.0
}

async fn wait_permission_request(
    events: &mut tokio::sync::mpsc::UnboundedReceiver<EngineEvent>,
    session: SessionId,
    request: &RequestId,
) {
    let matched = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while let Some(event) = events.recv().await {
            if let EngineEvent::Agent {
                session: event_session,
                event: AgentEvent::PermissionRequest { id, .. },
            } = event
                && event_session == session
                && id == *request
            {
                return true;
            }
        }
        false
    })
    .await;
    assert!(matches!(matched, Ok(true)), "permission request timed out");
}

async fn wait_permission_resolution(
    events: &mut tokio::sync::mpsc::UnboundedReceiver<EngineEvent>,
    session: SessionId,
    request: &RequestId,
) {
    let matched = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while let Some(event) = events.recv().await {
            if let EngineEvent::Agent {
                session: event_session,
                event: AgentEvent::PermissionResolved { id, .. },
            } = event
                && event_session == session
                && id == *request
            {
                return true;
            }
        }
        false
    })
    .await;
    assert!(
        matches!(matched, Ok(true)),
        "permission resolution timed out"
    );
}

async fn wait_question_request(
    events: &mut tokio::sync::mpsc::UnboundedReceiver<EngineEvent>,
    session: SessionId,
    request: &RequestId,
) {
    let matched = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while let Some(event) = events.recv().await {
            if let EngineEvent::Agent {
                session: event_session,
                event: AgentEvent::QuestionRequest { id, .. },
            } = event
                && event_session == session
                && id == *request
            {
                return true;
            }
        }
        false
    })
    .await;
    assert!(matches!(matched, Ok(true)), "question request timed out");
}

async fn wait_question_resolution(
    events: &mut tokio::sync::mpsc::UnboundedReceiver<EngineEvent>,
    session: SessionId,
    request: &RequestId,
) {
    let matched = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while let Some(event) = events.recv().await {
            if let EngineEvent::Agent {
                session: event_session,
                event: AgentEvent::QuestionResolved { id, .. },
            } = event
                && event_session == session
                && id == *request
            {
                return true;
            }
        }
        false
    })
    .await;
    assert!(matches!(matched, Ok(true)), "question resolution timed out");
}

async fn remote_resolution_round(
    index: usize,
    permission: bool,
    clients: &mut [(
        tokio::sync::mpsc::UnboundedSender<EngineCommand>,
        tokio::sync::mpsc::UnboundedReceiver<EngineEvent>,
    )],
    engine_outbox: &tokio::sync::mpsc::UnboundedSender<EngineEvent>,
    engine_inbox: &mut tokio::sync::mpsc::UnboundedReceiver<EngineCommand>,
) -> u128 {
    let event = if permission {
        permission_event(index)
    } else {
        question_event(index)
    };
    let EngineEvent::Agent { session, event } = event else {
        unreachable!();
    };
    let request = match &event {
        AgentEvent::PermissionRequest { id, .. } | AgentEvent::QuestionRequest { id, .. } => {
            id.clone()
        }
        _ => unreachable!(),
    };
    engine_outbox
        .send(EngineEvent::Agent { session, event })
        .unwrap();
    for (_, events) in clients.iter_mut() {
        if permission {
            wait_permission_request(events, session, &request).await;
        } else {
            wait_question_request(events, session, &request).await;
        }
    }

    let started = Instant::now();
    if permission {
        clients[0]
            .0
            .send(EngineCommand::RespondPermission {
                session,
                request: request.clone(),
                option: "allow-once".into(),
            })
            .unwrap();
        clients[1]
            .0
            .send(EngineCommand::RespondPermission {
                session,
                request: request.clone(),
                option: "reject-once".into(),
            })
            .unwrap();
    } else {
        let mut alternate = question_answers();
        alternate[0].1 = "Big bang".into();
        clients[0]
            .0
            .send(EngineCommand::RespondQuestion {
                session,
                request: request.clone(),
                answers: question_answers().into(),
            })
            .unwrap();
        clients[1]
            .0
            .send(EngineCommand::RespondQuestion {
                session,
                request: request.clone(),
                answers: alternate.into(),
            })
            .unwrap();
    }

    let forwarded = tokio::time::timeout(std::time::Duration::from_secs(5), engine_inbox.recv())
        .await
        .unwrap()
        .unwrap();
    if permission {
        assert!(matches!(forwarded, EngineCommand::RespondPermission { .. }));
    } else {
        assert!(matches!(forwarded, EngineCommand::RespondQuestion { .. }));
    }

    let mut slowest = 0_u128;
    for (_, events) in clients.iter_mut() {
        if permission {
            wait_permission_resolution(events, session, &request).await;
        } else {
            wait_question_resolution(events, session, &request).await;
        }
        slowest = slowest.max(started.elapsed().as_nanos());
    }
    slowest
}

async fn remote_resolution_bench(rounds: usize, client_count: usize, permission: bool) {
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
    let (server_commands, mut engine_inbox) = tokio::sync::mpsc::unbounded_channel();
    let (engine_outbox, engine_events) = tokio::sync::mpsc::unbounded_channel();
    let server = tokio::spawn(serve_remote_engine(
        listener,
        "bench-token".into(),
        hl_core::NodeId::from_u128(88),
        "bench-node".into(),
        EngineHandle {
            commands: server_commands,
            events: engine_events,
        },
    ));
    let mut clients = Vec::new();
    for index in 0..client_count {
        let EngineHandle { commands, events } = connect_remote(RemoteClientOptions {
            endpoint: endpoint.clone(),
            token: "bench-token".into(),
            client: format!("bench-{index}"),
        });
        clients.push((commands, events));
    }
    let warmup = 16.min(rounds / 4);
    let mut latencies = Vec::new();
    for index in 0..rounds + warmup {
        let latency = remote_resolution_round(
            index,
            permission,
            &mut clients,
            &engine_outbox,
            &mut engine_inbox,
        )
        .await;
        if index >= warmup {
            latencies.push(latency);
        }
    }
    latencies.sort_unstable();
    let kind = if permission { "permission" } else { "question" };
    println!(
        "remote_{kind} clients={client_count} rounds={rounds} p50_us={:.2} p95_us={:.2} mean_us={:.2}",
        percentile(&latencies, 50),
        percentile(&latencies, 95),
        latencies.iter().sum::<u128>() as f64 / rounds as f64 / 1000.0
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), engine_inbox.recv())
            .await
            .is_err(),
        "duplicate response reached the engine"
    );
    server.abort();
}

fn main() {
    let entries = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(2048);
    let rounds = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(20_000);
    measure_live("permission", entries, true);
    measure_live("question", entries, false);
    measure_resolved_live("permission", entries, true);
    measure_resolved_live("question", entries, false);
    measure_ops("permission", rounds, true);
    measure_ops("question", rounds, false);
    measure_resolution_sharing();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        remote_resolution_bench(128, 2, true).await;
        remote_resolution_bench(128, 2, false).await;
        remote_resolution_bench(64, 8, true).await;
        remote_resolution_bench(64, 8, false).await;
    });
}

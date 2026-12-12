use hl_core::{
    AgentEvent, EngineCommand, EngineEvent, NodeId, QuestionAnswers, RequestId, SessionId,
    SessionStatus,
};
use hl_engine::EngineHandle;
use hl_engine::fake::{self, FakeOptions};
use hl_engine::remote::{
    EngineServerFrame, RemoteClientOptions, connect_remote, serve_remote_engine,
};
use serde_json::json;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region};
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;

#[global_allocator]
static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> = &INSTRUMENTED_SYSTEM;

fn answers(count: usize, answer_bytes: usize) -> QuestionAnswers {
    (0..count)
        .map(|index| {
            if index == 0 {
                ("Strategy".to_owned(), "a".repeat(answer_bytes))
            } else {
                (format!("question-{index}"), "b".repeat(answer_bytes))
            }
        })
        .collect::<Vec<_>>()
        .into()
}

async fn wait_for(
    client: &mut EngineHandle,
    description: &str,
    mut matches: impl FnMut(&EngineEvent) -> bool,
) -> EngineEvent {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let Some(event) = client.events.recv().await else {
                panic!("connection closed waiting for {description}");
            };
            if matches(&event) {
                return event;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {description}"))
}

async fn waiting_permission(client: &mut EngineHandle) -> (SessionId, RequestId) {
    let mut histories: HashMap<SessionId, Vec<AgentEvent>> = HashMap::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let Some(event) = client.events.recv().await else {
                panic!("connection closed before the waiting session replayed");
            };
            match event {
                EngineEvent::History {
                    session, events, ..
                } => {
                    histories.insert(session, events);
                }
                EngineEvent::SessionStatus {
                    session,
                    status: SessionStatus::WaitingPermission,
                } => {
                    let request = histories
                        .get(&session)
                        .and_then(|events| {
                            events.iter().rev().find_map(|event| match event {
                                AgentEvent::PermissionRequest { id, .. } => Some(id.clone()),
                                _ => None,
                            })
                        })
                        .expect("waiting session should have a permission request");
                    return (session, request);
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for the fake waiting permission")
}

async fn drain_quiet(client: &mut EngineHandle) {
    loop {
        match tokio::time::timeout(Duration::from_millis(20), client.events.recv()).await {
            Ok(Some(_)) => {}
            Ok(None) => panic!("connection closed while draining"),
            Err(_) => return,
        }
    }
}

async fn wait_turn_finished(client: &mut EngineHandle, session: SessionId) {
    let mut ended = false;
    let mut idle = false;
    while !(ended && idle) {
        let Some(event) = client.events.recv().await else {
            panic!("connection closed waiting for turn completion");
        };
        match event {
            EngineEvent::Agent {
                session: event_session,
                event: AgentEvent::TurnEnded(_),
            } if event_session == session => ended = true,
            EngineEvent::SessionStatus {
                session: event_session,
                status: SessionStatus::Idle,
            } if event_session == session => idle = true,
            _ => {}
        }
    }
}

async fn wait_turn_finished_counting_question_resolution(
    client: &mut EngineHandle,
    session: SessionId,
    request: &RequestId,
) -> usize {
    let mut ended = false;
    let mut idle = false;
    let mut duplicates = 0;
    while !(ended && idle) {
        let Some(event) = client.events.recv().await else {
            panic!("connection closed waiting for turn completion");
        };
        match event {
            EngineEvent::Agent {
                session: event_session,
                event: AgentEvent::TurnEnded(_),
            } if event_session == session => ended = true,
            EngineEvent::Agent {
                session: event_session,
                event: AgentEvent::QuestionResolved { id, .. },
            } if event_session == session && id == *request => duplicates += 1,
            EngineEvent::SessionStatus {
                session: event_session,
                status: SessionStatus::Idle,
            } if event_session == session => idle = true,
            _ => {}
        }
    }
    duplicates
}

async fn wait_question_request(client: &mut EngineHandle, session: SessionId) -> RequestId {
    let event = wait_for(client, "question request", |event| {
        matches!(
            event,
            EngineEvent::Agent {
                session: event_session,
                event: AgentEvent::QuestionRequest { .. },
            } if *event_session == session
        )
    })
    .await;
    let EngineEvent::Agent {
        event: AgentEvent::QuestionRequest { id, .. },
        ..
    } = event
    else {
        unreachable!()
    };
    id
}

struct RaceMeasurement {
    client_a_us: u128,
    client_b_us: u128,
    fanout_us: u128,
    turn_us: u128,
}

async fn race_resolution(
    first: &mut EngineHandle,
    second: &mut EngineHandle,
    session: SessionId,
    request: RequestId,
    answer_bytes: usize,
) -> RaceMeasurement {
    let first_answers = answers(1, answer_bytes);
    let second_answers = answers(1, answer_bytes.saturating_mul(2));
    let started = Instant::now();
    first
        .commands
        .send(EngineCommand::RespondQuestion {
            session,
            request: request.clone(),
            answers: first_answers,
        })
        .unwrap();
    second
        .commands
        .send(EngineCommand::RespondQuestion {
            session,
            request: request.clone(),
            answers: second_answers,
        })
        .unwrap();

    let mut first_seen = None;
    let mut second_seen = None;
    let mut winning_answers = None;
    while first_seen.is_none() || second_seen.is_none() {
        tokio::select! {
            event = first.events.recv() => {
                let Some(EngineEvent::Agent {
                    session: event_session,
                    event: AgentEvent::QuestionResolved { id, answers },
                }) = event else { continue };
                if event_session == session && id == request {
                    first_seen = Some(started.elapsed());
                    if let Some(winning) = &winning_answers {
                        assert_eq!(*winning, answers, "clients observed different winners");
                    } else {
                        winning_answers = Some(answers);
                    }
                }
            }
            event = second.events.recv() => {
                let Some(EngineEvent::Agent {
                    session: event_session,
                    event: AgentEvent::QuestionResolved { id, answers },
                }) = event else { continue };
                if event_session == session && id == request {
                    second_seen = Some(started.elapsed());
                    if let Some(winning) = &winning_answers {
                        assert_eq!(*winning, answers, "clients observed different winners");
                    } else {
                        winning_answers = Some(answers);
                    }
                }
            }
        }
    }
    assert!(winning_answers.is_some());
    let fanout = started.elapsed();
    let first_duplicates =
        wait_turn_finished_counting_question_resolution(first, session, &request).await;
    let second_duplicates =
        wait_turn_finished_counting_question_resolution(second, session, &request).await;
    assert_eq!(
        first_duplicates + second_duplicates,
        0,
        "duplicate question resolutions were broadcast"
    );
    RaceMeasurement {
        client_a_us: first_seen.unwrap().as_micros(),
        client_b_us: second_seen.unwrap().as_micros(),
        fanout_us: fanout.as_micros(),
        turn_us: started.elapsed().as_micros(),
    }
}

fn percentile(sorted: &[u128], percentile: f64) -> u128 {
    let index = ((sorted.len() - 1) as f64 * percentile).round() as usize;
    sorted[index]
}

fn summarize(values: &mut [u128]) -> serde_json::Value {
    values.sort_unstable();
    json!({
        "min_us": values[0],
        "p50_us": percentile(values, 0.50),
        "p95_us": percentile(values, 0.95),
        "max_us": values[values.len() - 1],
    })
}

fn encoding_report(session: SessionId) -> serde_json::Value {
    let scenarios = [
        ("single-short", 1, 16),
        ("single-typical", 1, 80),
        ("wide-typical", 8, 80),
        ("wide-large", 8, 1024),
    ];
    let mut rows = Vec::new();
    for (name, count, answer_bytes) in scenarios {
        let payload = answers(count, answer_bytes);
        let request = RequestId::new(format!("bench-{name}"));
        let command = EngineCommand::RespondQuestion {
            session,
            request: request.clone(),
            answers: payload.clone(),
        };
        let event = EngineServerFrame::Event {
            seq: 1,
            event: EngineEvent::Agent {
                session,
                event: AgentEvent::QuestionResolved {
                    id: request.clone(),
                    answers: payload.clone(),
                },
            },
        };
        let command_bincode = bincode::serialize(&command).unwrap().len();
        let command_json = serde_json::to_vec(&command).unwrap().len();
        let event_bincode = bincode::serialize(&event).unwrap().len();
        let event_json = serde_json::to_vec(&event).unwrap().len();

        const CLONES: usize = 1024;
        let legacy_request = request.to_string();
        let legacy_answers = payload.to_vec();
        let mut shared_clones = Vec::with_capacity(CLONES);
        let shared_region = Region::new(GLOBAL);
        let shared_started = Instant::now();
        for _ in 0..CLONES {
            shared_clones.push((request.clone(), payload.clone()));
        }
        let shared_clone_ns = shared_started.elapsed().as_nanos() as f64 / CLONES as f64;
        let shared_stats = shared_region.change();
        let shared_retained = shared_stats.bytes_allocated - shared_stats.bytes_deallocated;
        drop(shared_clones);

        let mut deep_clones = Vec::with_capacity(CLONES);
        let deep_region = Region::new(GLOBAL);
        let deep_started = Instant::now();
        for _ in 0..CLONES {
            deep_clones.push((legacy_request.clone(), legacy_answers.clone()));
        }
        let deep_clone_ns = deep_started.elapsed().as_nanos() as f64 / CLONES as f64;
        let deep_stats = deep_region.change();
        let deep_retained = deep_stats.bytes_allocated - deep_stats.bytes_deallocated;
        drop(deep_clones);

        rows.push(json!({
            "scenario": name,
            "questions": count,
            "answer_bytes_each": answer_bytes,
            "payload_utf8_bytes": payload.iter().map(|(question, answer)| question.len() + answer.len()).sum::<usize>(),
            "command_bincode_bytes": command_bincode,
            "command_json_bytes": command_json,
            "event_bincode_bytes": event_bincode,
            "event_json_bytes": event_json,
            "event_json_to_bincode_ratio": event_json as f64 / event_bincode as f64,
            "shared_clone_ns_per_clone": shared_clone_ns,
            "deep_clone_ns_per_clone": deep_clone_ns,
            "deep_to_shared_clone_speedup": deep_clone_ns / shared_clone_ns,
            "shared_clone_retained_bytes_per_clone": shared_retained as f64 / CLONES as f64,
            "deep_clone_retained_bytes_per_clone": deep_retained as f64 / CLONES as f64,
            "retained_bytes_reduction_pct": 100.0 * (deep_retained - shared_retained) as f64 / deep_retained as f64,
            "deep_to_shared_retained_ratio": (shared_retained != 0)
                .then_some(deep_retained as f64 / shared_retained as f64),
        }));
    }
    serde_json::Value::Array(rows)
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let iterations = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(100);
    let answer_bytes = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(80);
    let output = std::env::args()
        .nth(3)
        .unwrap_or_else(|| "/tmp/hyperlattice-request-resolution-benchmark.json".into());

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
    let engine = fake::spawn(FakeOptions {
        step_delay: Duration::ZERO,
        ..FakeOptions::default()
    });
    let server = tokio::spawn(serve_remote_engine(
        listener,
        "token".into(),
        NodeId::from_u128(77),
        "resolution-bench".into(),
        engine,
    ));
    tokio::task::yield_now().await;

    let connect = |name: &str| {
        connect_remote(RemoteClientOptions {
            endpoint: endpoint.clone(),
            token: "token".into(),
            client: name.into(),
        })
    };
    let mut first = connect("first");
    let (session, permission) = waiting_permission(&mut first).await;
    let mut second = connect("second");
    let _ = wait_for(&mut second, "waiting session status", |event| {
        matches!(
            event,
            EngineEvent::SessionStatus {
                session: event_session,
                status: SessionStatus::WaitingPermission,
            } if *event_session == session
        )
    })
    .await;
    drain_quiet(&mut first).await;
    drain_quiet(&mut second).await;

    first
        .commands
        .send(EngineCommand::RespondPermission {
            session,
            request: permission,
            option: "allow".into(),
        })
        .unwrap();
    wait_turn_finished(&mut first, session).await;
    wait_turn_finished(&mut second, session).await;
    drain_quiet(&mut first).await;
    drain_quiet(&mut second).await;

    let mut fanout = Vec::new();
    let mut turns = Vec::new();
    let mut client_a_latencies = Vec::new();
    let mut client_b_latencies = Vec::new();
    for _ in 0..iterations {
        first
            .commands
            .send(EngineCommand::Prompt {
                session,
                text: "ask me a question".into(),
                attachments: Vec::new(),
            })
            .unwrap();
        let request = wait_question_request(&mut first, session).await;
        let second_request = wait_question_request(&mut second, session).await;
        assert_eq!(request, second_request);
        let measurement =
            race_resolution(&mut first, &mut second, session, request, answer_bytes).await;
        fanout.push(measurement.fanout_us);
        turns.push(measurement.turn_us);
        client_a_latencies.push(measurement.client_a_us);
        client_b_latencies.push(measurement.client_b_us);
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    let report = json!({
        "workload": {
            "iterations": iterations,
            "clients": 2,
            "answer_bytes": answer_bytes,
            "transport": "loopback tcp remote engine",
            "backend": "fake engine with zero step delay",
        },
        "atomic_question_resolution": {
            "client_a_us": summarize(&mut client_a_latencies),
            "client_b_us": summarize(&mut client_b_latencies),
            "full_fanout_us": summarize(&mut fanout),
            "turn_completion_us": summarize(&mut turns),
        },
        "atomic_question_resolution_note": "turn completion includes the fake backend's scripted post-answer output; use fanout latency for prompt-dismissal UX",
        "wire_and_memory": encoding_report(session),
        "wire_and_memory_note": "clone rows isolate the request id plus answers payload retained or copied when a resolution event is cloned; they exclude transport buffers and the outer event envelope, and a null ratio means the shared clones retained zero heap bytes per clone",
    });
    let text = serde_json::to_string_pretty(&report).unwrap();
    std::fs::write(&output, format!("{text}\n")).unwrap();
    println!("{text}");
    server.abort();
}

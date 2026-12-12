use hl_core::{
    AgentEvent, EngineCommand, EngineEvent, NodeId, QuestionAnswers, RequestId, SessionId,
    SessionStatus,
};
use hl_engine::EngineHandle;
use hl_engine::fake::{self, FakeOptions};
use hl_engine::remote::{RemoteClientOptions, connect_remote, serve_remote_engine};
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::time::Duration;
use tokio::net::TcpListener;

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

async fn wait_for_agent(
    client: &mut EngineHandle,
    session: SessionId,
    mut matches: impl FnMut(&AgentEvent) -> bool,
    description: &str,
) -> AgentEvent {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let Some(EngineEvent::Agent {
                session: event_session,
                event,
            }) = client.events.recv().await
            else {
                continue;
            };
            if event_session == session && matches(&event) {
                return event;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {description}"))
}

async fn wait_turn_finished(
    client: &mut EngineHandle,
    session: SessionId,
    resolution: Option<&RequestId>,
) -> usize {
    let mut ended = false;
    let mut idle = false;
    let mut resolutions = 0;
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
            } if event_session == session && Some(&id) == resolution => resolutions += 1,
            EngineEvent::SessionStatus {
                session: event_session,
                status: SessionStatus::Idle,
            } if event_session == session => idle = true,
            _ => {}
        }
    }
    resolutions
}

fn answers(answer: &str) -> QuestionAnswers {
    vec![("Strategy".to_owned(), answer.to_owned())].into()
}

#[tokio::test]
async fn remote_clients_observe_one_atomic_question_winner() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
    let engine = fake::spawn(FakeOptions {
        step_delay: Duration::ZERO,
        ..FakeOptions::default()
    });
    let server = tokio::spawn(serve_remote_engine(
        listener,
        "token".into(),
        NodeId::from_u128(78),
        "resolution-test".into(),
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
    first
        .commands
        .send(EngineCommand::RespondPermission {
            session,
            request: permission,
            option: "allow".into(),
        })
        .unwrap();
    wait_turn_finished(&mut first, session, None).await;

    let mut second = connect("second");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(
                second.events.recv().await,
                Some(EngineEvent::Snapshot(snapshot))
                    if snapshot.sessions.iter().any(|meta| meta.id == session)
            ) {
                break;
            }
        }
    })
    .await
    .expect("second client did not receive the session");

    first
        .commands
        .send(EngineCommand::Prompt {
            session,
            text: "ask me a question".into(),
            attachments: Vec::new(),
        })
        .unwrap();
    let question = match wait_for_agent(
        &mut first,
        session,
        |event| matches!(event, AgentEvent::QuestionRequest { .. }),
        "first question request",
    )
    .await
    {
        AgentEvent::QuestionRequest { id, .. } => id,
        _ => unreachable!(),
    };
    let second_question = match wait_for_agent(
        &mut second,
        session,
        |event| matches!(event, AgentEvent::QuestionRequest { .. }),
        "second question request",
    )
    .await
    {
        AgentEvent::QuestionRequest { id, .. } => id,
        _ => unreachable!(),
    };
    assert_eq!(question, second_question);

    first
        .commands
        .send(EngineCommand::RespondQuestion {
            session,
            request: question.clone(),
            answers: answers("first wins"),
        })
        .unwrap();
    second
        .commands
        .send(EngineCommand::RespondQuestion {
            session,
            request: question.clone(),
            answers: answers("second loses"),
        })
        .unwrap();

    let first_resolution = wait_for_agent(
        &mut first,
        session,
        |event| matches!(event, AgentEvent::QuestionResolved { id, .. } if *id == question),
        "first question resolution",
    )
    .await;
    let second_resolution = wait_for_agent(
        &mut second,
        session,
        |event| matches!(event, AgentEvent::QuestionResolved { id, .. } if *id == question),
        "second question resolution",
    )
    .await;
    let AgentEvent::QuestionResolved {
        answers: first_answers,
        ..
    } = first_resolution
    else {
        unreachable!()
    };
    let AgentEvent::QuestionResolved {
        answers: second_answers,
        ..
    } = second_resolution
    else {
        unreachable!()
    };
    assert_eq!(first_answers, second_answers);

    let first_extra = wait_turn_finished(&mut first, session, Some(&question)).await;
    let second_extra = wait_turn_finished(&mut second, session, Some(&question)).await;
    assert_eq!(first_extra + second_extra, 0, "duplicate winner broadcasts");
    server.abort();
}

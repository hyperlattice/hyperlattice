use futures_util::{SinkExt, StreamExt};
use hl_engine::cloud::{
    AcpPromptSubmission, AcpSessionStatus, AcpStreamEvent, AcpStreamState, CloudError,
    CloudFleetDriver, CloudStreamPromptState, CloudStreamSession, DevinAcpClient,
    DevinCloudBackend, DevinCloudCli, MessageSource, SessionsQuery,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

fn response(id: &Value, result: Value) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
    .to_string()
}

fn notification(session_id: &str, update: Value) -> String {
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": session_id,
            "update": update,
        },
    })
    .to_string()
}

#[tokio::test]
async fn acp_streaming_prompt_receives_text_and_turn_completion() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut websocket = tokio_tungstenite::accept_async(socket).await.unwrap();
        while let Some(frame) = websocket.next().await {
            let Ok(Message::Text(text)) = frame else {
                continue;
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            let method = request["method"].as_str().unwrap();
            let id = request["id"].clone();
            match method {
                "initialize" => {
                    assert_eq!(request["params"]["protocolVersion"], 2);
                    websocket
                        .send(Message::Text(
                            response(
                                &id,
                                json!({
                                    "protocolVersion": 2,
                                    "info": {"name":"mock-devin","version":"1"},
                                    "capabilities": {}
                                }),
                            )
                            .into(),
                        ))
                        .await
                        .unwrap();
                }
                "session/new" => {
                    assert_eq!(request["params"]["_meta"]["cognition.ai/orgId"], "org-test");
                    websocket
                        .send(Message::Text(
                            response(&id, json!({"sessionId":"devin-one"})).into(),
                        ))
                        .await
                        .unwrap();
                }
                "session/prompt" => {
                    websocket
                        .send(Message::Text(
                            response(&id, json!({"messageId":"user-message"})).into(),
                        ))
                        .await
                        .unwrap();
                    for update in [
                        json!({"sessionUpdate":"state_update","state":"running"}),
                        json!({
                            "sessionUpdate":"agent_message_chunk",
                            "messageId":"agent-message",
                            "content":{"type":"text","text":"hello"}
                        }),
                        json!({
                            "sessionUpdate":"agent_message_chunk",
                            "messageId":"agent-message",
                            "content":{"type":"text","text":" world"}
                        }),
                        json!({"sessionUpdate":"usage_update","used":53000,"size":200000,"cost":{"amount":0.045,"currency":"USD"}}),
                        json!({
                            "sessionUpdate":"state_update",
                            "state":"idle",
                            "stopReason":"end_turn"
                        }),
                    ] {
                        websocket
                            .send(Message::Text(notification("devin-one", update).into()))
                            .await
                            .unwrap();
                    }
                }
                other => panic!("unexpected ACP method {other}"),
            }
        }
    });

    let client = DevinAcpClient::with_url(
        format!("ws://127.0.0.1:{port}/acp/live"),
        "test-token",
        Some("org-test"),
    )
    .unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&events);
    let outcome = client
        .stream_prompt("say hello", move |event| {
            captured.lock().unwrap().push(event);
        })
        .await
        .unwrap();

    assert_eq!(outcome.session_id, "devin-one");
    assert_eq!(outcome.stop_reason, "end_turn");
    assert_eq!(outcome.events, 5);
    let events = events.lock().unwrap();
    assert_eq!(events[0], AcpStreamEvent::State(AcpStreamState::Running));
    assert_eq!(
        events[1],
        AcpStreamEvent::AgentText {
            message_id: "agent-message".to_owned().into(),
            text: "hello".to_owned(),
        }
    );
    assert_eq!(
        events[2],
        AcpStreamEvent::AgentText {
            message_id: "agent-message".to_owned().into(),
            text: " world".to_owned(),
        }
    );
    assert_eq!(
        events[3],
        AcpStreamEvent::Usage(hl_engine::cloud::AcpStreamUsage {
            used: 53_000,
            size: 200_000,
            cost: hl_engine::cloud::AcpStreamUsageCost::Amount {
                amount: 0.045,
                currency: "USD".to_owned(),
            },
        })
    );
    assert_eq!(
        events[4],
        AcpStreamEvent::State(AcpStreamState::Idle {
            stop_reason: "end_turn".to_owned()
        })
    );
    drop(events);
    server.abort();
}

#[tokio::test]
async fn acp_batch_multiplexes_independent_prompts_on_one_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut websocket = tokio_tungstenite::accept_async(socket).await.unwrap();
        let mut next_session = 1;
        while let Some(frame) = websocket.next().await {
            let Ok(Message::Text(text)) = frame else {
                continue;
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            let method = request["method"].as_str().unwrap();
            let id = request["id"].clone();
            match method {
                "initialize" => {
                    websocket
                        .send(Message::Text(
                            response(
                                &id,
                                json!({
                                    "protocolVersion": 2,
                                    "info": {"name":"mock-devin","version":"1"},
                                    "capabilities": {}
                                }),
                            )
                            .into(),
                        ))
                        .await
                        .unwrap();
                }
                "session/new" => {
                    let session_id = format!("devin-{next_session}");
                    next_session += 1;
                    websocket
                        .send(Message::Text(
                            response(&id, json!({"sessionId":session_id})).into(),
                        ))
                        .await
                        .unwrap();
                }
                "session/prompt" => {
                    let session_id = request["params"]["sessionId"].as_str().unwrap().to_owned();
                    websocket
                        .send(Message::Text(
                            response(&id, json!({"messageId":format!("user-{session_id}")})).into(),
                        ))
                        .await
                        .unwrap();
                    for update in [
                        json!({"sessionUpdate":"state_update","state":"running"}),
                        json!({
                            "sessionUpdate":"agent_message_chunk",
                            "messageId":format!("agent-{session_id}"),
                            "content":{"type":"text","text":format!("done {session_id}")}
                        }),
                        json!({
                            "sessionUpdate":"state_update",
                            "state":"idle",
                            "stopReason":"end_turn"
                        }),
                    ] {
                        websocket
                            .send(Message::Text(notification(&session_id, update).into()))
                            .await
                            .unwrap();
                    }
                }
                other => panic!("unexpected ACP method {other}"),
            }
        }
    });

    let client = DevinAcpClient::with_url(
        format!("ws://127.0.0.1:{port}/acp/live"),
        "test-token",
        Some("org-test"),
    )
    .unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&events);
    let outcomes = client
        .stream_prompt_batch(
            vec!["first".to_owned(), "second".to_owned()],
            move |event| captured.lock().unwrap().push(event),
        )
        .await
        .unwrap();

    assert_eq!(outcomes.len(), 2);
    assert_eq!(outcomes[0].session_id, "devin-1");
    assert_eq!(outcomes[1].session_id, "devin-2");
    assert!(
        outcomes
            .iter()
            .all(|outcome| outcome.stop_reason == "end_turn")
    );
    let events = events.lock().unwrap();
    assert_eq!(events.len(), 6);
    assert!(events.iter().any(|event| {
        &*event.session_id == "devin-1"
            && event.event
                == AcpStreamEvent::AgentText {
                    message_id: "agent-devin-1".to_owned().into(),
                    text: "done devin-1".to_owned(),
                }
    }));
    assert!(events.iter().any(|event| {
        &*event.session_id == "devin-2"
            && event.event
                == AcpStreamEvent::AgentText {
                    message_id: "agent-devin-2".to_owned().into(),
                    text: "done devin-2".to_owned(),
                }
    }));
    drop(events);
    server.abort();
}

#[test]
fn acp_rejects_invalid_idempotency_keys() {
    assert!(AcpPromptSubmission::with_idempotency_key("prompt", "").is_err());
    assert!(AcpPromptSubmission::with_idempotency_key("prompt", "x".repeat(256)).is_err());
}

#[test]
fn acp_rejects_plaintext_non_loopback_hostnames() {
    assert!(
        DevinAcpClient::with_url(
            "ws://localhost.example.test/acp/live",
            "test-token",
            Some("org-test"),
        )
        .is_err()
    );
    assert!(
        DevinAcpClient::with_url(
            "ws://127.0.0.1.evil.example/acp/live",
            "test-token",
            Some("org-test"),
        )
        .is_err()
    );
}

#[tokio::test]
async fn acp_clean_disconnect_before_idle_returns_an_error() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut websocket = tokio_tungstenite::accept_async(socket).await.unwrap();
        while let Some(frame) = websocket.next().await {
            let Ok(Message::Text(text)) = frame else {
                continue;
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            let id = request["id"].clone();
            match request["method"].as_str().unwrap() {
                "initialize" => websocket.send(Message::Text(response(&id, json!({"protocolVersion":2,"info":{"name":"mock","version":"1"},"capabilities":{}})).into())).await.unwrap(),
                "session/new" => websocket.send(Message::Text(response(&id, json!({"sessionId":"devin-one"})).into())).await.unwrap(),
                "session/prompt" => {
                    websocket.send(Message::Text(response(&id, json!({"messageId":"user-message"})).into())).await.unwrap();
                    websocket.send(Message::Text(notification("devin-one", json!({"sessionUpdate":"state_update","state":"running"})).into())).await.unwrap();
                    websocket.close(None).await.unwrap();
                    break;
                }
                other => panic!("unexpected ACP method {other}"),
            }
        }
    });
    let client = DevinAcpClient::with_url(
        format!("ws://127.0.0.1:{port}/acp/live"),
        "test-token",
        Some("org-test"),
    )
    .unwrap();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        client.stream_prompt("disconnect", |_| {}),
    )
    .await
    .expect("stream hung after websocket close");
    assert!(result.is_err());
    server.abort();
}

#[tokio::test]
async fn acp_full_agent_message_snapshot_is_forwarded() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut websocket = tokio_tungstenite::accept_async(socket).await.unwrap();
        while let Some(frame) = websocket.next().await {
            let Ok(Message::Text(text)) = frame else {
                continue;
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            let id = request["id"].clone();
            match request["method"].as_str().unwrap() {
                "initialize" => websocket.send(Message::Text(response(&id, json!({"protocolVersion":2,"info":{"name":"mock","version":"1"},"capabilities":{}})).into())).await.unwrap(),
                "session/new" => websocket.send(Message::Text(response(&id, json!({"sessionId":"devin-one"})).into())).await.unwrap(),
                "session/prompt" => {
                    websocket.send(Message::Text(response(&id, json!({"messageId":"user-message"})).into())).await.unwrap();
                    for update in [
                        json!({"sessionUpdate":"state_update","state":"running"}),
                        json!({"sessionUpdate":"agent_message","messageId":"agent-message","content":[{"type":"text","text":"Build passed"}]}),
                        json!({"sessionUpdate":"agent_message","messageId":"agent-message","content":[]}),
                        json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
                    ] {
                        websocket.send(Message::Text(notification("devin-one", update).into())).await.unwrap();
                    }
                }
                other => panic!("unexpected ACP method {other}"),
            }
        }
    });
    let client = DevinAcpClient::with_url(
        format!("ws://127.0.0.1:{port}/acp/live"),
        "test-token",
        Some("org-test"),
    )
    .unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&events);
    client
        .stream_prompt("snapshot", move |event| {
            captured.lock().unwrap().push(event)
        })
        .await
        .unwrap();
    assert!(events.lock().unwrap().iter().any(|event| {
        *event
            == AcpStreamEvent::AgentMessageSnapshot {
                message_id: "agent-message".to_owned().into(),
                text: "Build passed".to_owned(),
            }
    }));
    assert!(events.lock().unwrap().iter().any(|event| {
        *event
            == AcpStreamEvent::AgentMessageSnapshot {
                message_id: "agent-message".to_owned().into(),
                text: String::new(),
            }
    }));
    server.abort();
}

#[tokio::test]
async fn acp_single_prompt_filters_child_sessions_and_early_update_floods() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut websocket = tokio_tungstenite::accept_async(socket).await.unwrap();
        while let Some(frame) = websocket.next().await {
            let Ok(Message::Text(text)) = frame else {
                continue;
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            let id = request["id"].clone();
            match request["method"].as_str().unwrap() {
                "initialize" => websocket.send(Message::Text(response(&id, json!({"protocolVersion":2,"info":{"name":"mock","version":"1"},"capabilities":{}})).into())).await.unwrap(),
                "session/new" => websocket.send(Message::Text(response(&id, json!({"sessionId":"devin-parent"})).into())).await.unwrap(),
                "session/prompt" => {
                    for index in 0..129 {
                        websocket.send(Message::Text(notification("devin-parent", json!({"sessionUpdate":"agent_message_chunk","messageId":"agent-message","content":{"type":"text","text":format!("parent-{index}")}})).into())).await.unwrap();
                    }
                    websocket.send(Message::Text(notification("devin-child", json!({"sessionUpdate":"agent_message_chunk","messageId":"child-message","content":{"type":"text","text":"child"}})).into())).await.unwrap();
                    websocket.send(Message::Text(notification("devin-child", json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"})).into())).await.unwrap();
                    websocket.send(Message::Text(response(&id, json!({"messageId":"user-message"})).into())).await.unwrap();
                    for update in [
                        json!({"sessionUpdate":"state_update","state":"running"}),
                        json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
                    ] {
                        websocket.send(Message::Text(notification("devin-parent", update).into())).await.unwrap();
                    }
                }
                other => panic!("unexpected ACP method {other}"),
            }
        }
    });
    let client = DevinAcpClient::with_url(
        format!("ws://127.0.0.1:{port}/acp/live"),
        "test-token",
        Some("org-test"),
    )
    .unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&events);
    let outcome = client
        .stream_prompt("flood", move |event| captured.lock().unwrap().push(event))
        .await
        .unwrap();
    let events = events.lock().unwrap();
    assert_eq!(outcome.session_id, "devin-parent");
    assert_eq!(events.len(), 131);
    assert!(
        events.iter().all(
            |event| !matches!(event, AcpStreamEvent::AgentText { text, .. } if text == "child")
        )
    );
    server.abort();
}

#[tokio::test]
async fn acp_batch_setup_error_reports_started_worker_ids() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut websocket = tokio_tungstenite::accept_async(socket).await.unwrap();
        let mut new_sessions = 0;
        while let Some(frame) = websocket.next().await {
            let Ok(Message::Text(text)) = frame else {
                continue;
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            let id = request["id"].clone();
            match request["method"].as_str().unwrap() {
                "initialize" => websocket.send(Message::Text(response(&id, json!({"protocolVersion":2,"info":{"name":"mock","version":"1"},"capabilities":{}})).into())).await.unwrap(),
                "session/new" => {
                    new_sessions += 1;
                    if new_sessions == 1 {
                        websocket.send(Message::Text(response(&id, json!({"sessionId":"devin-started"})).into())).await.unwrap();
                    } else {
                        websocket.send(Message::Text(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,"message":"capacity"}}).to_string().into())).await.unwrap();
                    }
                }
                "session/prompt" => websocket.send(Message::Text(response(&id, json!({"messageId":"user-message"})).into())).await.unwrap(),
                other => panic!("unexpected ACP method {other}"),
            }
        }
    });
    let client = DevinAcpClient::with_url(
        format!("ws://127.0.0.1:{port}/acp/live"),
        "test-token",
        Some("org-test"),
    )
    .unwrap();
    let error = client
        .stream_prompt_batch(vec!["one".to_owned(), "two".to_owned()], |_| {})
        .await
        .unwrap_err();
    match error {
        CloudError::Stream {
            started_sessions, ..
        } => {
            assert_eq!(
                started_sessions,
                vec![CloudStreamSession {
                    prompt_index: 0,
                    session_id: "devin-started".to_owned(),
                    prompt_state: CloudStreamPromptState::Accepted,
                }]
            );
        }
        other => panic!("unexpected error: {other}"),
    }
    server.abort();
}

#[tokio::test]
async fn acp_batch_ready_workers_do_not_wait_for_slow_provisioning() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut websocket = tokio_tungstenite::accept_async(socket).await.unwrap();
        let mut delayed_new = None;
        let mut new_sessions = 0;
        while let Some(frame) = websocket.next().await {
            let Ok(Message::Text(text)) = frame else {
                continue;
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            let id = request["id"].clone();
            match request["method"].as_str().unwrap() {
                "initialize" => websocket.send(Message::Text(response(&id, json!({"protocolVersion":2,"info":{"name":"mock","version":"1"},"capabilities":{}})).into())).await.unwrap(),
                "session/new" => {
                    new_sessions += 1;
                    if new_sessions == 1 {
                        websocket.send(Message::Text(response(&id, json!({"sessionId":"devin-one"})).into())).await.unwrap();
                    } else {
                        delayed_new = Some(id);
                    }
                }
                "session/prompt" => {
                    let session_id = request["params"]["sessionId"].as_str().unwrap().to_owned();
                    if session_id == "devin-one" && let Some(delayed) = delayed_new.take() {
                        websocket.send(Message::Text(response(&delayed, json!({"sessionId":"devin-two"})).into())).await.unwrap();
                    }
                    websocket.send(Message::Text(response(&id, json!({"messageId":"user-message"})).into())).await.unwrap();
                    for update in [
                        json!({"sessionUpdate":"state_update","state":"running"}),
                        json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
                    ] {
                        websocket.send(Message::Text(notification(&session_id, update).into())).await.unwrap();
                    }
                }
                other => panic!("unexpected ACP method {other}"),
            }
        }
    });
    let client = DevinAcpClient::with_url(
        format!("ws://127.0.0.1:{port}/acp/live"),
        "test-token",
        Some("org-test"),
    )
    .unwrap();
    let outcomes = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        client.stream_prompt_batch(vec!["one".to_owned(), "two".to_owned()], |_| {}),
    )
    .await
    .expect("ready worker waited for slow session provisioning")
    .unwrap();
    assert_eq!(outcomes.len(), 2);
    server.abort();
}

#[tokio::test]
async fn acp_resume_synchronizes_current_state_without_replay() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut websocket = tokio_tungstenite::accept_async(socket).await.unwrap();
        while let Some(frame) = websocket.next().await {
            let Ok(Message::Text(text)) = frame else {
                continue;
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            let id = request["id"].clone();
            match request["method"].as_str().unwrap() {
                "initialize" => websocket.send(Message::Text(response(&id, json!({"protocolVersion":2,"info":{"name":"mock","version":"1"},"capabilities":{}})).into())).await.unwrap(),
                "session/resume" => {
                    let session_id = request["params"]["sessionId"].as_str().unwrap().to_owned();
                    if session_id == "devin-one" {
                        for update in [
                            json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
                            json!({"sessionUpdate":"state_update","state":"running"}),
                            json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
                        ] {
                            websocket.send(Message::Text(notification(&session_id, update).into())).await.unwrap();
                        }
                    } else {
                        websocket.send(Message::Text(notification(&session_id, json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"})).into())).await.unwrap();
                    }
                    websocket.send(Message::Text(response(&id, json!({})).into())).await.unwrap();
                }
                other => panic!("unexpected ACP method {other}"),
            }
        }
    });
    let client = DevinAcpClient::with_url(
        format!("ws://127.0.0.1:{port}/acp/live"),
        "test-token",
        Some("org-test"),
    )
    .unwrap();
    let outcomes = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        client
            .stream_resumed_sessions(vec!["devin-one".to_owned(), "devin-two".to_owned()], |_| {}),
    )
    .await
    .expect("repeated idle transitions deadlocked resume")
    .unwrap();
    assert_eq!(outcomes.len(), 2);
    assert!(
        outcomes
            .iter()
            .all(|outcome| outcome.stop_reason == "end_turn")
    );
    server.abort();
}

#[tokio::test]
async fn acp_prompt_close_before_reply_is_unconfirmed() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut websocket = tokio_tungstenite::accept_async(socket).await.unwrap();
        while let Some(frame) = websocket.next().await {
            let Ok(Message::Text(text)) = frame else {
                continue;
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            let id = request["id"].clone();
            match request["method"].as_str().unwrap() {
                "initialize" => websocket.send(Message::Text(response(&id, json!({"protocolVersion":2,"info":{"name":"mock","version":"1"},"capabilities":{}})).into())).await.unwrap(),
                "session/new" => websocket.send(Message::Text(response(&id, json!({"sessionId":"devin-one"})).into())).await.unwrap(),
                "session/prompt" => {
                    websocket.send(Message::Text(notification("devin-one", json!({"sessionUpdate":"user_message","messageId":"user-message","content":[{"type":"text","text":"hello"}]})).into())).await.unwrap();
                    websocket.close(None).await.unwrap();
                    break;
                }
                other => panic!("unexpected ACP method {other}"),
            }
        }
    });
    let client = DevinAcpClient::with_url(
        format!("ws://127.0.0.1:{port}/acp/live"),
        "test-token",
        Some("org-test"),
    )
    .unwrap();
    let error = client
        .stream_prompt_batch(vec!["hello".to_owned()], |_| {})
        .await
        .unwrap_err();
    match error {
        CloudError::Stream {
            started_sessions, ..
        } => {
            assert_eq!(
                started_sessions[0].prompt_state,
                CloudStreamPromptState::Unconfirmed
            );
        }
        other => panic!("unexpected error: {other}"),
    }
    server.abort();
}

#[tokio::test]
async fn fleet_driver_uses_configured_streaming_backend() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut websocket = tokio_tungstenite::accept_async(socket).await.unwrap();
        while let Some(frame) = websocket.next().await {
            let Ok(Message::Text(text)) = frame else {
                continue;
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            let id = request["id"].clone();
            match request["method"].as_str().unwrap() {
                "initialize" => websocket.send(Message::Text(response(&id, json!({"protocolVersion":2,"info":{"name":"mock","version":"1"},"capabilities":{}})).into())).await.unwrap(),
                "session/new" => websocket.send(Message::Text(response(&id, json!({"sessionId":"devin-one"})).into())).await.unwrap(),
                "session/prompt" => {
                    websocket.send(Message::Text(response(&id, json!({"messageId":"user-message"})).into())).await.unwrap();
                    for update in [
                        json!({"sessionUpdate":"state_update","state":"running"}),
                        json!({"sessionUpdate":"agent_message_chunk","messageId":"agent-message","content":{"type":"text","text":"hello"}}),
                        json!({"sessionUpdate":"agent_message_chunk","messageId":"agent-message","content":{"type":"text","text":" world"}}),
                        json!({"sessionUpdate":"usage_update","used":100,"size":200,"cost":{"amount":0.01,"currency":"USD"}}),
                        json!({"sessionUpdate":"usage_update","used":120,"size":200}),
                        json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
                    ] {
                        websocket.send(Message::Text(notification("devin-one", update).into())).await.unwrap();
                    }
                }
                other => panic!("unexpected ACP method {other}"),
            }
        }
    });
    let acp = DevinAcpClient::with_url(
        format!("ws://127.0.0.1:{port}/acp/live"),
        "test-token",
        Some("org-test"),
    )
    .unwrap();
    let backend = DevinCloudBackend::new(None, DevinCloudCli::default()).with_acp(Some(acp));
    let mut driver = CloudFleetDriver::new(backend, SessionsQuery::default());
    let outcomes = driver
        .stream_prompt_batch(vec!["hello".to_owned()], |_| {})
        .await
        .unwrap();
    assert_eq!(outcomes[0].session_id, "devin-one");
    assert!(driver.cache("devin-one").is_none());
    let cache = driver.stream_cache("devin-one").unwrap();
    let message = cache.tail().latest().unwrap();
    assert_eq!(
        message.event_id,
        "acp:devin-one:agent-message:agent-message"
    );
    assert_eq!(message.source, MessageSource::Devin);
    assert_eq!(message.text, "hello world");
    let usage = driver.worker_usage("devin-one").unwrap();
    assert_eq!(usage.context_used, 120);
    assert_eq!(usage.context_size, 200);
    let cost = usage.cost.as_ref().unwrap();
    assert_eq!(cost.amount, 0.01);
    assert_eq!(cost.currency, "USD");
    server.abort();
}

#[tokio::test]
async fn fleet_driver_empty_snapshot_clears_streamed_output() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut websocket = tokio_tungstenite::accept_async(socket).await.unwrap();
        while let Some(frame) = websocket.next().await {
            let Ok(Message::Text(text)) = frame else {
                continue;
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            let id = request["id"].clone();
            match request["method"].as_str().unwrap() {
                "initialize" => websocket.send(Message::Text(response(&id, json!({"protocolVersion":2,"info":{"name":"mock","version":"1"},"capabilities":{}})).into())).await.unwrap(),
                "session/new" => websocket.send(Message::Text(response(&id, json!({"sessionId":"devin-one"})).into())).await.unwrap(),
                "session/prompt" => {
                    websocket.send(Message::Text(response(&id, json!({"messageId":"user-message"})).into())).await.unwrap();
                    for update in [
                        json!({"sessionUpdate":"state_update","state":"running"}),
                        json!({"sessionUpdate":"agent_message","messageId":"agent-message","content":[{"type":"text","text":"Build passed"}]}),
                        json!({"sessionUpdate":"agent_message","messageId":"agent-message","content":[]}),
                        json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
                    ] {
                        websocket.send(Message::Text(notification("devin-one", update).into())).await.unwrap();
                    }
                }
                other => panic!("unexpected ACP method {other}"),
            }
        }
    });
    let acp = DevinAcpClient::with_url(
        format!("ws://127.0.0.1:{port}/acp/live"),
        "test-token",
        Some("org-test"),
    )
    .unwrap();
    let backend = DevinCloudBackend::new(None, DevinCloudCli::default()).with_acp(Some(acp));
    let mut driver = CloudFleetDriver::new(backend, SessionsQuery::default());
    driver
        .stream_prompt_batch(vec!["snapshot".to_owned()], |_| {})
        .await
        .unwrap();
    let cache = driver.stream_cache("devin-one").unwrap();
    assert!(
        !cache
            .tail()
            .messages()
            .any(|message| message.event_id == "acp:devin-one:agent-message:agent-message")
    );
    server.abort();
}

#[tokio::test]
async fn fleet_driver_steers_resumed_workers_over_streaming() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut websocket = tokio_tungstenite::accept_async(socket).await.unwrap();
        while let Some(frame) = websocket.next().await {
            let Ok(Message::Text(text)) = frame else {
                continue;
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            let id = request["id"].clone();
            match request["method"].as_str().unwrap() {
                "initialize" => websocket.send(Message::Text(response(&id, json!({"protocolVersion":2,"info":{"name":"mock","version":"1"},"capabilities":{}})).into())).await.unwrap(),
                "session/resume" => {
                    assert_eq!(request["params"]["sessionId"], "devin-one");
                    websocket.send(Message::Text(notification("devin-one", json!({"sessionUpdate":"state_update","state":"running"})).into())).await.unwrap();
                    websocket.send(Message::Text(response(&id, json!({"sessionId":"devin-one"})).into())).await.unwrap();
                }
                "session/prompt" => {
                    assert_eq!(request["params"]["idempotencyKey"], "retry-continue");
                    for update in [
                        json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
                        json!({"sessionUpdate":"user_message","messageId":"user-two","content":[{"type":"text","text":"continue"}]}),
                    ] {
                        websocket.send(Message::Text(notification("devin-one", update).into())).await.unwrap();
                    }
                    websocket.send(Message::Text(response(&id, json!({"messageId":"user-two"})).into())).await.unwrap();
                    for update in [
                        json!({"sessionUpdate":"state_update","state":"running"}),
                        json!({"sessionUpdate":"agent_message_chunk","messageId":"agent-two","content":{"type":"text","text":"follow up"}}),
                        json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
                    ] {
                        websocket.send(Message::Text(notification("devin-one", update).into())).await.unwrap();
                    }
                }
                other => panic!("unexpected ACP method {other}"),
            }
        }
    });
    let acp = DevinAcpClient::with_url(
        format!("ws://127.0.0.1:{port}/acp/live"),
        "test-token",
        Some("org-test"),
    )
    .unwrap();
    let backend = DevinCloudBackend::new(None, DevinCloudCli::default()).with_acp(Some(acp));
    let mut driver = CloudFleetDriver::new(backend, SessionsQuery::default());
    let outcomes = driver
        .stream_steered_prompt_submissions(
            vec![(
                "devin-one".to_owned(),
                AcpPromptSubmission::with_idempotency_key("continue", "retry-continue").unwrap(),
            )],
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(outcomes[0].session_id, "devin-one");
    assert!(driver.cache("devin-one").is_none());
    assert_eq!(
        driver
            .stream_cache("devin-one")
            .unwrap()
            .tail()
            .latest()
            .unwrap()
            .text,
        "follow up"
    );
    server.abort();
}

#[tokio::test]
async fn steered_stream_ignores_idle_snapshot_after_prompt_echo() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut websocket = tokio_tungstenite::accept_async(socket).await.unwrap();
        while let Some(frame) = websocket.next().await {
            let Ok(Message::Text(text)) = frame else {
                continue;
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            let id = request["id"].clone();
            match request["method"].as_str().unwrap() {
                "initialize" => websocket.send(Message::Text(response(&id, json!({"protocolVersion":2,"info":{"name":"mock","version":"1"},"capabilities":{}})).into())).await.unwrap(),
                "session/resume" => websocket.send(Message::Text(response(&id, json!({"sessionId":"devin-one"})).into())).await.unwrap(),
                "session/prompt" => {
                    websocket.send(Message::Text(response(&id, json!({"messageId":"user-two"})).into())).await.unwrap();
                    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                    for update in [
                        json!({"sessionUpdate":"user_message","messageId":"user-two","content":[{"type":"text","text":"continue"}]}),
                        json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
                        json!({"sessionUpdate":"state_update","state":"running"}),
                        json!({"sessionUpdate":"agent_message_chunk","messageId":"agent-two","content":{"type":"text","text":"late output"}}),
                        json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
                    ] {
                        websocket.send(Message::Text(notification("devin-one", update).into())).await.unwrap();
                    }
                }
                other => panic!("unexpected ACP method {other}"),
            }
        }
    });
    let acp = DevinAcpClient::with_url(
        format!("ws://127.0.0.1:{port}/acp/live"),
        "test-token",
        Some("org-test"),
    )
    .unwrap();
    let backend = DevinCloudBackend::new(None, DevinCloudCli::default()).with_acp(Some(acp));
    let mut driver = CloudFleetDriver::new(backend, SessionsQuery::default());
    let outcomes = driver
        .stream_steered_prompts(
            vec![("devin-one".to_owned(), "continue".to_owned())],
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(outcomes[0].events, 5);
    assert_eq!(
        driver
            .stream_cache("devin-one")
            .unwrap()
            .tail()
            .latest()
            .unwrap()
            .text,
        "late output"
    );
    server.abort();
}

#[tokio::test]
async fn deduplicated_steering_retry_completes_at_acceptance() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut websocket = tokio_tungstenite::accept_async(socket).await.unwrap();
        while let Some(frame) = websocket.next().await {
            let Ok(Message::Text(text)) = frame else {
                continue;
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            let id = request["id"].clone();
            match request["method"].as_str().unwrap() {
                "initialize" => websocket.send(Message::Text(response(&id, json!({"protocolVersion":2,"info":{"name":"mock","version":"1"},"capabilities":{}})).into())).await.unwrap(),
                "session/resume" => websocket.send(Message::Text(response(&id, json!({"sessionId":"devin-one"})).into())).await.unwrap(),
                "session/prompt" => {
                    assert_eq!(request["params"]["idempotencyKey"], "retry-key");
                    // A deduplicated retry returns the original insertion without echoing it again.
                    websocket.send(Message::Text(response(&id, json!({"messageId":"user-original"})).into())).await.unwrap();
                }
                other => panic!("unexpected ACP method {other}"),
            }
        }
    });
    let client = DevinAcpClient::with_url(
        format!("ws://127.0.0.1:{port}/acp/live"),
        "test-token",
        Some("org-test"),
    )
    .unwrap();
    let outcomes = client
        .stream_steered_prompt_submissions(
            vec![(
                "devin-one".to_owned(),
                AcpPromptSubmission::retry_with_idempotency_key("continue", "retry-key").unwrap(),
            )],
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].session_id, "devin-one");
    assert_eq!(outcomes[0].stop_reason, "accepted_unobserved");
    assert_eq!(outcomes[0].events, 0);
    server.abort();
}

#[tokio::test]
async fn fleet_driver_checks_statuses_over_one_streaming_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut websocket = tokio_tungstenite::accept_async(socket).await.unwrap();
        while let Some(frame) = websocket.next().await {
            let Ok(Message::Text(text)) = frame else {
                continue;
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            let id = request["id"].clone();
            match request["method"].as_str().unwrap() {
                "initialize" => websocket.send(Message::Text(response(&id, json!({"protocolVersion":2,"info":{"name":"mock","version":"1"},"capabilities":{}})).into())).await.unwrap(),
                "session/status" => {
                    let session_id = request["params"]["sessionId"].as_str().unwrap();
                    let result = if session_id == "devin-open" {
                        json!({"status":"open","state":{"state":"running"}})
                    } else if session_id == "devin-custom" {
                        json!({"status":"_parked"})
                    } else {
                        json!({"status":"saved"})
                    };
                    websocket.send(Message::Text(response(&id, result).into())).await.unwrap();
                }
                other => panic!("unexpected ACP method {other}"),
            }
        }
    });
    let acp = DevinAcpClient::with_url(
        format!("ws://127.0.0.1:{port}/acp/live"),
        "test-token",
        Some("org-test"),
    )
    .unwrap();
    let backend = DevinCloudBackend::new(None, DevinCloudCli::default()).with_acp(Some(acp));
    let driver = CloudFleetDriver::new(backend, SessionsQuery::default());
    let outcomes = driver
        .stream_worker_statuses(vec![
            "devin-open".to_owned(),
            "devin-saved".to_owned(),
            "devin-custom".to_owned(),
        ])
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 3);
    assert_eq!(outcomes[0].session_id, "devin-open");
    assert_eq!(outcomes[0].status, AcpSessionStatus::Open);
    assert_eq!(outcomes[0].foreground_state, Some(AcpStreamState::Running));
    assert_eq!(outcomes[1].session_id, "devin-saved");
    assert_eq!(outcomes[1].status, AcpSessionStatus::Saved);
    assert_eq!(outcomes[1].foreground_state, None);
    assert_eq!(outcomes[2].session_id, "devin-custom");
    assert_eq!(outcomes[2].status, AcpSessionStatus::Saved);
    assert!(outcomes.iter().all(|outcome| outcome.error.is_none()));
    server.abort();
}

#[tokio::test]
async fn fleet_driver_cancels_active_work_over_streaming() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let cancellations = Arc::new(Mutex::new(Vec::new()));
    let server_cancellations = Arc::clone(&cancellations);
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut websocket = tokio_tungstenite::accept_async(socket).await.unwrap();
        while let Some(frame) = websocket.next().await {
            let Ok(Message::Text(text)) = frame else {
                continue;
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            let id = request["id"].clone();
            match request["method"].as_str().unwrap() {
                "initialize" => websocket.send(Message::Text(response(&id, json!({"protocolVersion":2,"info":{"name":"mock","version":"1"},"capabilities":{}})).into())).await.unwrap(),
                "session/resume" => {
                    let session_id = request["params"]["sessionId"].as_str().unwrap();
                    websocket.send(Message::Text(response(&id, json!({"sessionId":session_id})).into())).await.unwrap();
                }
                "session/cancel" => {
                    server_cancellations.lock().unwrap().push(request["params"]["sessionId"].as_str().unwrap().to_owned());
                }
                "session/status" => {
                    let session_id = request["params"]["sessionId"].as_str().unwrap();
                    websocket.send(Message::Text(response(&id, json!({"sessionId":session_id,"state":"open"})).into())).await.unwrap();
                }
                other => panic!("unexpected ACP method {other}"),
            }
        }
    });
    let acp = DevinAcpClient::with_url(
        format!("ws://127.0.0.1:{port}/acp/live"),
        "test-token",
        Some("org-test"),
    )
    .unwrap();
    let backend = DevinCloudBackend::new(None, DevinCloudCli::default()).with_acp(Some(acp));
    let mut driver = CloudFleetDriver::new(backend, SessionsQuery::default());
    let outcomes = driver
        .cancel_active_workers(vec!["devin-one".to_owned(), "devin-two".to_owned()])
        .await
        .unwrap();
    assert!(outcomes.iter().all(|outcome| outcome.cancelled));
    let mut seen = cancellations.lock().unwrap().clone();
    seen.sort();
    assert_eq!(seen, ["devin-one", "devin-two"]);
    server.abort();
}

#[tokio::test]
async fn acp_cancellation_reports_per_worker_failures() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let cancellations = Arc::new(Mutex::new(Vec::new()));
    let server_cancellations = Arc::clone(&cancellations);
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut websocket = tokio_tungstenite::accept_async(socket).await.unwrap();
        while let Some(frame) = websocket.next().await {
            let Ok(Message::Text(text)) = frame else {
                continue;
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            let id = request["id"].clone();
            match request["method"].as_str().unwrap() {
                "initialize" => websocket.send(Message::Text(response(&id, json!({"protocolVersion":2,"info":{"name":"mock","version":"1"},"capabilities":{}})).into())).await.unwrap(),
                "session/resume" => {
                    let session_id = request["params"]["sessionId"].as_str().unwrap();
                    if session_id == "devin-missing" {
                        websocket.send(Message::Text(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"missing"}}).to_string().into())).await.unwrap();
                    } else {
                        websocket.send(Message::Text(response(&id, json!({"sessionId":session_id})).into())).await.unwrap();
                    }
                }
                "session/cancel" => server_cancellations.lock().unwrap().push(request["params"]["sessionId"].as_str().unwrap().to_owned()),
                "session/status" => websocket.send(Message::Text(response(&id, json!({"sessionId":"devin-one","state":"open"})).into())).await.unwrap(),
                other => panic!("unexpected ACP method {other}"),
            }
        }
    });
    let acp = DevinAcpClient::with_url(
        format!("ws://127.0.0.1:{port}/acp/live"),
        "test-token",
        Some("org-test"),
    )
    .unwrap();
    let outcomes = acp
        .cancel_active_sessions(vec!["devin-one".to_owned(), "devin-missing".to_owned()])
        .await
        .unwrap();
    assert!(outcomes[0].cancelled);
    assert!(!outcomes[1].cancelled);
    assert!(outcomes[1].error.is_some());
    assert_eq!(cancellations.lock().unwrap().as_slice(), ["devin-one"]);
    server.abort();
}

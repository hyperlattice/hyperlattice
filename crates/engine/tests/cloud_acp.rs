use futures_util::{SinkExt, StreamExt};
use hl_engine::cloud::{AcpStreamEvent, AcpStreamState, DevinAcpClient};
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

fn notification(update: Value) -> String {
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "devin-one",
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
                        json!({
                            "sessionUpdate":"state_update",
                            "state":"idle",
                            "stopReason":"end_turn"
                        }),
                    ] {
                        websocket
                            .send(Message::Text(notification(update).into()))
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
    assert_eq!(outcome.events, 4);
    let events = events.lock().unwrap();
    assert_eq!(events[0], AcpStreamEvent::State(AcpStreamState::Running));
    assert_eq!(events[1], AcpStreamEvent::AgentText("hello".to_owned()));
    assert_eq!(events[2], AcpStreamEvent::AgentText(" world".to_owned()));
    assert_eq!(
        events[3],
        AcpStreamEvent::State(AcpStreamState::Idle {
            stop_reason: "end_turn".to_owned()
        })
    );
    drop(events);
    server.abort();
}

use hl_mux::client::MuxClient;
use hl_mux::server::run_server;
use hl_mux::wire::{Request, Response, SpawnRequest};
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn shell_spawn() -> SpawnRequest {
    SpawnRequest {
        argv: vec!["/bin/bash".into()],
        cwd: None,
        keep_open: false,
        shell: None,
        shell_none: true,
        interactive: false,
        env: Vec::new(),
        label: None,
    }
}

async fn server_client() -> (TempDir, MuxClient) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    tokio::spawn(run_server(root.clone(), 100));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            return (temp, client);
        }
        assert!(Instant::now() < deadline, "server did not start");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn session_split_input_capture_resize_and_close() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("it".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let Response::CreatedPane(split) = client
        .request(Request::CreatePane {
            session: Some(session.clone()),
            window: None,
            anchor: None,
            direction: Some(hl_mux::model::SplitDirection::Right),
            ratio: 50,
            new_window: false,
            focus: true,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let first = created.pane_ids[0].to_string();
    let second = split.pane_ids[0].to_string();
    client
        .request(Request::Input {
            pane: first.clone(),
            session: Some(session.clone()),
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                b"echo mux-integration-ok\n",
            ),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let capture = loop {
        let Response::Capture(capture) = client
            .request(Request::Capture {
                pane: Some(first.clone()),
                session: Some(session.clone()),
                window: None,
                format: hl_mux::model::CaptureFormat::Text,
                trim: true,
                unwrap: false,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        let bytes = base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            &capture.bytes_base64,
        )
        .unwrap();
        let text = String::from_utf8_lossy(&bytes);
        if text.contains("mux-integration-ok") {
            break text.into_owned();
        }
        assert!(
            Instant::now() < deadline,
            "capture did not contain shell output: {text}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert!(capture.contains("echo mux-integration-ok"));

    let Response::Panes(panes) = client
        .request(Request::ListPanes {
            session: Some(session.clone()),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(panes.len(), 2);
    assert!(panes.iter().all(|pane| pane.cols <= 40));

    client
        .request(Request::AttachResize {
            session: session.clone(),
            rows: 30,
            cols: 100,
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let Response::Panes(panes) = client
            .request(Request::ListPanes {
                session: Some(session.clone()),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        if panes.iter().all(|pane| pane.rows == 30) {
            break;
        }
        assert!(Instant::now() < deadline, "panes did not resize");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    client
        .request(Request::ClosePanes {
            targets: vec![second],
            session: Some(session.clone()),
        })
        .await
        .unwrap();
    let Response::Panes(panes) = client
        .request(Request::ListPanes {
            session: Some(session.clone()),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(panes.len(), 1);
    assert_eq!(panes[0].cols, 100);
    assert_eq!(panes[0].rows, 30);
}

#[tokio::test]
async fn wait_reports_command_exit_status() {
    let (_temp, client) = server_client().await;
    let spawn = SpawnRequest {
        argv: vec!["/bin/bash".into(), "-lc".into(), "exit 23".into()],
        cwd: None,
        keep_open: false,
        shell: None,
        shell_none: true,
        interactive: false,
        env: Vec::new(),
        label: Some("waiter".into()),
    };
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("wait".into()),
            window_label: None,
            spawn,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let Response::Wait(result) = client
        .request(Request::Wait {
            target: "waiter".into(),
            session: Some(created.session_id.to_string()),
            timeout_ms: Some(5_000),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(result.exit_status, Some(23));
    assert!(!result.timed_out);
}

#[tokio::test]
async fn event_subscription_rejects_unknown_sessions() {
    let (_temp, client) = server_client().await;
    assert!(
        client
            .request(Request::SubscribeEvents {
                session: Some("missing".into()),
                all: false,
            })
            .await
            .is_err()
    );
}

#[tokio::test]
async fn pane_exit_events_include_window_and_status() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: None,
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let pane = created.pane_ids[0].to_string();
    client
        .request(Request::SubscribeEvents {
            session: Some(session.clone()),
            all: false,
        })
        .await
        .unwrap();
    let mut events = client.events();
    client
        .request(Request::Input {
            pane,
            session: Some(session),
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                b"exit 7\n",
            ),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let event = tokio::time::timeout(Duration::from_millis(200), events.recv()).await;
        if let Ok(Ok(event)) = event
            && event.kind == "pane_exited"
            && event.data["exit_status"] == serde_json::json!(7)
        {
            assert_eq!(event.window, Some(created.window_id.clone()));
            break;
        }
        assert!(Instant::now() < deadline, "pane exit event was not emitted");
    }
}

#[tokio::test]
async fn keep_open_pane_exit_does_not_finish_window_wait() {
    let (_temp, client) = server_client().await;
    let mut spawn = shell_spawn();
    spawn.keep_open = true;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: None,
            window_label: None,
            spawn,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let window = created.window_id.to_string();
    let pane = created.pane_ids[0].to_string();
    client
        .request(Request::Input {
            pane,
            session: Some(session.clone()),
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                b"exit 7\n",
            ),
        })
        .await
        .unwrap();
    let Response::Wait(wait) = client
        .request(Request::Wait {
            target: window,
            session: Some(session),
            timeout_ms: Some(300),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(wait.timed_out);
}

#[tokio::test]
async fn closing_last_pane_emits_window_closed() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: None,
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    client
        .request(Request::SubscribeEvents {
            session: Some(session.clone()),
            all: false,
        })
        .await
        .unwrap();
    let mut events = client.events();
    client
        .request(Request::CloseWindow {
            target: created.window_id.to_string(),
            session: Some(session),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let event = tokio::time::timeout(Duration::from_millis(200), events.recv()).await;
        if let Ok(Ok(event)) = event
            && event.kind == "window_closed"
        {
            assert_eq!(event.window, Some(created.window_id.clone()));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "window close event was not emitted"
        );
    }
}

#[tokio::test]
async fn session_and_window_waits_preserve_final_exit_status() {
    let (_temp, client) = server_client().await;
    let client = std::sync::Arc::new(client);
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: None,
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let window = created.window_id.to_string();
    let pane = created.pane_ids[0].to_string();

    let wait_client = std::sync::Arc::clone(&client);
    let wait_window = window.clone();
    let wait_session = session.clone();
    let window_task = tokio::spawn(async move {
        wait_client
            .request(Request::Wait {
                target: wait_window,
                session: Some(wait_session),
                timeout_ms: Some(5_000),
            })
            .await
    });
    let wait_client = std::sync::Arc::clone(&client);
    let wait_session = session.clone();
    let session_task = tokio::spawn(async move {
        wait_client
            .request(Request::Wait {
                target: wait_session,
                session: None,
                timeout_ms: Some(5_000),
            })
            .await
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    client
        .request(Request::Input {
            pane,
            session: Some(session),
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                b"sleep 0.2; exit 0\n",
            ),
        })
        .await
        .unwrap();

    let Response::Wait(window_wait) = window_task.await.unwrap().unwrap() else {
        panic!("unexpected response");
    };
    assert_eq!(window_wait.exit_status, Some(0));
    let Response::Wait(session_wait) = session_task.await.unwrap().unwrap() else {
        panic!("unexpected response");
    };
    assert_eq!(session_wait.exit_status, Some(0));
}

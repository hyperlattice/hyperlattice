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
async fn read_only_clients_can_observe_but_not_modify() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    tokio::spawn(run_server(root.clone(), 100));
    let deadline = Instant::now() + Duration::from_secs(5);
    let client = loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            break client;
        }
        assert!(Instant::now() < deadline, "server did not start");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let file = hl_mux::server::read_server_file(&root).unwrap();
    assert!(file.read_only_token.is_some());
    assert_ne!(file.read_only_token.as_deref(), Some(file.token.as_str()));

    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("readonly-it".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let pane = created.pane_ids[0].clone();
    let read_only = MuxClient::connect_root_read_only(&root, false)
        .await
        .unwrap();

    let Response::Sessions(sessions) = read_only.request(Request::ListSessions).await.unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(sessions.iter().any(|item| item.id == created.session_id));

    let input_error = read_only
        .request(Request::Input {
            pane: pane.to_string(),
            session: Some(session.clone()),
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                b"echo forbidden\n",
            ),
        })
        .await
        .unwrap_err();
    assert!(input_error.to_string().contains("read-only"));
    let resize_error = read_only
        .request(Request::AttachResize {
            session: session.clone(),
            rows: 30,
            cols: 100,
        })
        .await
        .unwrap_err();
    assert!(resize_error.to_string().contains("read-only"));
    let create_error = read_only
        .request(Request::NewSession {
            label: Some("forbidden".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap_err();
    assert!(create_error.to_string().contains("read-only"));

    read_only
        .input(&pane, b"echo read-only-frame-forbidden\n")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let Response::Capture(capture) = read_only
        .request(Request::Capture {
            pane: Some(pane.to_string()),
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
    assert!(!String::from_utf8_lossy(&bytes).contains("read-only-frame-forbidden"));

    client
        .input(&pane, b"echo admin-frame-allowed\n")
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let Response::Capture(capture) = client
            .request(Request::Capture {
                pane: Some(pane.to_string()),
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
        if String::from_utf8_lossy(&bytes).contains("admin-frame-allowed") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "admin input did not reach the pane"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn terminal_notifications_emit_mux_events() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("notify-it".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let pane = created.pane_ids[0].clone();
    let mut events = client.events();
    client
        .request(Request::SubscribeEvents {
            session: Some(session.clone()),
            all: false,
        })
        .await
        .unwrap();
    client
        .input(
            &pane,
            b"printf '\\e]9;4;1;25\\a\\e]9;build;complete;final\\a\\e]777;notify;Build;Passed;clean;final\\a'\n",
        )
        .await
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut seen = Vec::new();
    while seen.len() < 2 {
        assert!(Instant::now() < deadline, "missing notifications: {seen:?}");
        let event = tokio::time::timeout(Duration::from_millis(500), events.recv())
            .await
            .unwrap()
            .unwrap();
        if event.pane.as_ref() == Some(&pane) && event.kind == "pane_notification" {
            seen.push(event.data);
        }
    }
    assert_eq!(seen[0]["format"], serde_json::json!("osc9"));
    assert_eq!(seen[0]["text"], serde_json::json!("build;complete;final"));
    assert_eq!(seen[1]["format"], serde_json::json!("osc777"));
    assert_eq!(seen[1]["title"], serde_json::json!("Build"));
    assert_eq!(seen[1]["body"], serde_json::json!("Passed;clean;final"));
}

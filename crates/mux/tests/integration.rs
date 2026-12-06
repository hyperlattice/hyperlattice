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
        let capture = client
            .capture(
                Some(first.clone()),
                Some(session.clone()),
                None,
                hl_mux::model::CaptureFormat::Text,
                true,
                false,
            )
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&capture.bytes);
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
async fn legacy_capture_clients_keep_json_responses() {
    let (temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("legacy-capture".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let pane = created.pane_ids[0].clone();
    client
        .input(&pane, b"echo legacy-capture-ok\n")
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let capture = client
            .capture(
                Some(pane.to_string()),
                Some(created.session_id.to_string()),
                None,
                hl_mux::model::CaptureFormat::Text,
                true,
                false,
            )
            .await
            .unwrap();
        if String::from_utf8_lossy(&capture.bytes).contains("legacy-capture-ok") {
            break;
        }
        assert!(Instant::now() < deadline, "output did not appear");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let Response::Capture(generic_capture) = client
        .request(Request::Capture {
            pane: Some(pane.to_string()),
            session: Some(created.session_id.to_string()),
            window: None,
            format: hl_mux::model::CaptureFormat::Text,
            trim: true,
            unwrap: false,
        })
        .await
        .unwrap()
    else {
        panic!("generic capture request did not return a capture response");
    };
    let generic_bytes = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        &generic_capture.bytes_base64,
    )
    .unwrap();
    assert!(String::from_utf8_lossy(&generic_bytes).contains("legacy-capture-ok"));

    let file = hl_mux::server::read_server_file(temp.path()).unwrap();
    let mut stream = hl_mux::server::connect_stream(&file.endpoint)
        .await
        .unwrap();
    hl_mux::wire::write_frame(
        &mut stream,
        &hl_mux::wire::Frame::json(
            hl_mux::wire::FRAME_HELLO,
            &hl_mux::wire::Hello {
                token: file.token,
                protocol: hl_mux::model::PROTOCOL_VERSION,
                client: "legacy-test".into(),
                compression: false,
                binary_capture: false,
            },
        )
        .unwrap(),
    )
    .await
    .unwrap();
    let hello = hl_mux::wire::read_frame(&mut stream)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hello.kind, hl_mux::wire::FRAME_HELLO_OK);
    hl_mux::wire::write_frame(
        &mut stream,
        &hl_mux::wire::Frame::json(
            hl_mux::wire::FRAME_REQUEST,
            &hl_mux::wire::RequestEnvelope {
                request_id: 77,
                op: Request::Capture {
                    pane: Some(pane.to_string()),
                    session: Some(created.session_id.to_string()),
                    window: None,
                    format: hl_mux::model::CaptureFormat::Text,
                    trim: true,
                    unwrap: false,
                },
            },
        )
        .unwrap(),
    )
    .await
    .unwrap();
    let response = loop {
        let frame = hl_mux::wire::read_frame(&mut stream)
            .await
            .unwrap()
            .unwrap();
        if frame.kind == hl_mux::wire::FRAME_RESPONSE {
            break frame;
        }
    };
    let envelope: hl_mux::wire::ResponseEnvelope = response.parse_json().unwrap();
    assert_eq!(envelope.request_id, 77);
    assert!(envelope.error.is_none());
    let Some(Response::Capture(capture)) = envelope.response else {
        panic!("unexpected legacy response");
    };
    let bytes = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        &capture.bytes_base64,
    )
    .unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("legacy-capture-ok"));
}

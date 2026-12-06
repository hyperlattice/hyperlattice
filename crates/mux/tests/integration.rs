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
        scrollback: None,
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
async fn direct_input_frames_reach_panes() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("direct-input".into()),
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
        .input(&pane, b"echo direct-input-ok\n")
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Capture(capture) = client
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
            panic!("unexpected response");
        };
        let bytes = base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            &capture.bytes_base64,
        )
        .unwrap();
        let text = String::from_utf8_lossy(&bytes);
        if text.contains("direct-input-ok") {
            break;
        }
        assert!(Instant::now() < deadline, "capture missing output: {text}");
        tokio::time::sleep(Duration::from_millis(25)).await;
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
        scrollback: None,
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
async fn pane_spawn_scrollback_overrides_the_server_limit() {
    let (_temp, client) = server_client().await;
    let mut spawn = shell_spawn();
    spawn.scrollback = Some(2);
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("small-scrollback".into()),
            window_label: None,
            spawn,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let pane = created.pane_ids[0].to_string();
    client
        .request(Request::ResizePane {
            pane: pane.clone(),
            session: Some(session.clone()),
            rows: 2,
            cols: 40,
        })
        .await
        .unwrap();
    client
        .request(Request::Input {
            pane: pane.clone(),
            session: Some(session.clone()),
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                b"for i in $(seq 1 12); do echo n$i; done\n",
            ),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Capture(capture) = client
            .request(Request::Capture {
                pane: Some(pane.clone()),
                session: Some(session.clone()),
                window: None,
                format: hl_mux::model::CaptureFormat::Text,
                trim: false,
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
        if text.contains("n12") {
            assert!(
                !text.lines().map(str::trim_end).any(|line| line == "n1"),
                "old output survived: {text:?}"
            );
            break;
        }
        assert!(Instant::now() < deadline, "numbered output missing: {text}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn configured_listener_accepts_remote_style_clients() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    let probe = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    tokio::spawn(hl_mux::server::run_server_with_listen(
        root.clone(),
        100,
        hl_mux::server::ListenOptions {
            host: std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            port,
        },
    ));
    let deadline = Instant::now() + Duration::from_secs(5);
    let file = loop {
        if let Some(file) = hl_mux::server::read_server_file(&root) {
            break file;
        }
        assert!(Instant::now() < deadline, "server did not start");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(file.endpoint, format!("tcp://127.0.0.1:{port}"));
    let client = MuxClient::connect(&format!("tcp://localhost:{port}"), &file.token)
        .await
        .unwrap();
    assert!(matches!(
        client.request(Request::Ping).await.unwrap(),
        Response::Pong
    ));
}

#[tokio::test]
async fn shared_clipboard_copy_paste_and_clear() {
    let (_temp, client) = server_client().await;
    client
        .request(Request::SetClipboard {
            selection: "c".into(),
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                b"shared across sessions",
            ),
        })
        .await
        .unwrap();
    let Response::Clipboard(contents) = client
        .request(Request::GetClipboard {
            selection: Some("p".into()),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(contents.selection, "c");
    assert_eq!(contents.byte_len, b"shared across sessions".len());
    let bytes = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        &contents.bytes_base64,
    )
    .unwrap();
    assert_eq!(bytes, b"shared across sessions");

    client.request(Request::ClearClipboard).await.unwrap();
    assert!(
        client
            .request(Request::GetClipboard { selection: None })
            .await
            .is_err()
    );
}

#[tokio::test]
async fn osc52_copies_into_the_shared_clipboard() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("clipboard".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let pane = created.pane_ids[0].to_string();
    client
        .request(Request::Input {
            pane: pane.clone(),
            session: Some(created.session_id.to_string()),
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                b"printf '\\033]52;c;b3NjNTItY29weQ==\\007'\n",
            ),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(Response::Clipboard(contents)) = client
            .request(Request::GetClipboard {
                selection: Some("c".into()),
            })
            .await
        {
            let bytes = base64::Engine::decode(
                &base64::engine::general_purpose::STANDARD,
                &contents.bytes_base64,
            )
            .unwrap();
            assert_eq!(bytes, b"osc52-copy");
            break;
        }
        assert!(Instant::now() < deadline, "OSC 52 copy did not arrive");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

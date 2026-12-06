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
async fn moving_a_pane_to_another_session_preserves_live_state() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(source) = client
        .request(Request::NewSession {
            label: Some("source".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let Response::CreatedSession(destination) = client
        .request(Request::NewSession {
            label: Some("destination".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let source_session = source.session_id.to_string();
    let destination_session = destination.session_id.to_string();
    let moving = source.pane_ids[0].to_string();
    let Response::CreatedPane(split) = client
        .request(Request::CreatePane {
            session: Some(source_session.clone()),
            window: None,
            anchor: None,
            direction: Some(hl_mux::model::SplitDirection::Right),
            ratio: 50,
            new_window: false,
            focus: false,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let remaining = split.pane_ids[0].to_string();

    client
        .request(Request::Input {
            pane: moving.clone(),
            session: Some(source_session.clone()),
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                b"echo cross-session-marker\n",
            ),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Capture(capture) = client
            .request(Request::Capture {
                pane: Some(moving.clone()),
                session: Some(source_session.clone()),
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
        if text.contains("cross-session-marker") {
            break;
        }
        assert!(Instant::now() < deadline, "marker did not appear: {text}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let Response::MovedPane(moved) = client
        .request(Request::MovePane {
            pane: moving.clone(),
            session: Some(source_session.clone()),
            target_session: destination_session.clone(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(moved.session_id, destination.session_id);
    assert_eq!(moved.pane_id.to_string(), moving);

    let Response::Pane(inspected) = client
        .request(Request::InspectPane {
            target: moving.clone(),
            session: None,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(inspected.session, destination.session_id);
    assert_eq!(inspected.window, Some(moved.window_id.clone()));
    assert_eq!(inspected.rows, 24);
    assert_eq!(inspected.cols, 80);

    let Response::Panes(source_panes) = client
        .request(Request::ListPanes {
            session: Some(source_session.clone()),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(source_panes.len(), 1);
    assert_eq!(source_panes[0].id.to_string(), remaining);

    let Response::Windows(windows) = client
        .request(Request::ListWindows {
            session: Some(destination_session.clone()),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(windows.len(), 2);
    let active = windows.iter().find(|window| window.active).unwrap();
    assert_eq!(active.id, moved.window_id);
    assert!(active.panes.iter().any(|pane| pane.to_string() == moving));

    let Response::Capture(capture) = client
        .request(Request::Capture {
            pane: Some(moving),
            session: Some(destination_session),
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
    assert!(text.contains("cross-session-marker"));
}

#[tokio::test]
async fn moving_the_last_pane_removes_the_empty_source_session() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(source) = client
        .request(Request::NewSession {
            label: Some("empty-source".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let Response::CreatedSession(destination) = client
        .request(Request::NewSession {
            label: Some("receiving".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let pane = source.pane_ids[0].to_string();
    let Response::MovedPane(moved) = client
        .request(Request::MovePane {
            pane,
            session: Some(source.session_id.to_string()),
            target_session: destination.session_id.to_string(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(moved.session_id, destination.session_id);
    let Response::Sessions(sessions) = client.request(Request::ListSessions).await.unwrap() else {
        panic!("unexpected response");
    };
    assert!(
        !sessions
            .iter()
            .any(|session| session.id == source.session_id)
    );
    assert!(
        sessions
            .iter()
            .any(|session| session.id == destination.session_id)
    );
}

#[tokio::test]
async fn moving_the_last_pane_ends_the_attach_snapshot_stream() {
    let (temp, client) = server_client().await;
    let Response::CreatedSession(source) = client
        .request(Request::NewSession {
            label: Some("attached-source".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let Response::CreatedSession(destination) = client
        .request(Request::NewSession {
            label: Some("attached-destination".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let attach_client = MuxClient::connect_root(temp.path(), false).await.unwrap();
    let mut snapshots = attach_client.snapshots();
    attach_client
        .request(Request::Attach {
            session: source.session_id.to_string(),
            rows: 24,
            cols: 80,
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while snapshots.borrow_and_update().is_none() {
        assert!(Instant::now() < deadline, "initial snapshot missing");
        tokio::time::timeout(Duration::from_millis(500), snapshots.changed())
            .await
            .unwrap()
            .unwrap();
    }

    client
        .request(Request::MovePane {
            pane: source.pane_ids[0].to_string(),
            session: Some(source.session_id.to_string()),
            target_session: destination.session_id.to_string(),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        tokio::time::timeout(Duration::from_millis(500), snapshots.changed())
            .await
            .unwrap()
            .unwrap();
        if snapshots.borrow_and_update().is_none() {
            break;
        }
        assert!(Instant::now() < deadline, "snapshot stream did not end");
    }
}

#[tokio::test]
async fn transferring_a_window_moves_its_whole_live_layout() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(source) = client
        .request(Request::NewSession {
            label: Some("window-source".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let Response::CreatedSession(destination) = client
        .request(Request::NewSession {
            label: Some("window-destination".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let source_session = source.session_id.to_string();
    let first = source.pane_ids[0].to_string();
    let Response::CreatedPane(split) = client
        .request(Request::CreatePane {
            session: Some(source_session.clone()),
            window: Some("1".into()),
            anchor: None,
            direction: Some(hl_mux::model::SplitDirection::Right),
            ratio: 50,
            new_window: false,
            focus: false,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let second = split.pane_ids[0].to_string();
    for _ in 0..2 {
        client
            .request(Request::CreatePane {
                session: Some(source_session.clone()),
                window: None,
                anchor: None,
                direction: None,
                ratio: 50,
                new_window: true,
                focus: true,
                spawn: shell_spawn(),
            })
            .await
            .unwrap();
    }
    client
        .request(Request::Focus {
            session: Some(source_session.clone()),
            target: "2".into(),
        })
        .await
        .unwrap();
    let Response::Session(before_transfer) = client
        .request(Request::InspectSession {
            target: source_session.clone(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let transferred_window_id = before_transfer.windows[0].id.to_string();
    let focused_window_id = before_transfer.windows[1].id.to_string();
    client
        .request(Request::Input {
            pane: first.clone(),
            session: Some(source_session.clone()),
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                b"echo window-transfer-marker\n",
            ),
        })
        .await
        .unwrap();

    let Response::TransferredWindow(transferred) = client
        .request(Request::TransferWindow {
            window: transferred_window_id,
            session: None,
            target_session: destination.session_id.to_string(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(transferred.session_id, destination.session_id);
    assert_eq!(transferred.pane_ids.len(), 2);

    let Response::Session(source_inspection) = client
        .request(Request::InspectSession {
            target: source_session,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(source_inspection.windows.len(), 2);
    assert_eq!(
        source_inspection
            .windows
            .iter()
            .find(|window| window.active)
            .map(|window| window.id.to_string()),
        Some(focused_window_id)
    );
    assert!(
        !source_inspection
            .panes
            .iter()
            .any(|pane| pane.id.to_string() == first || pane.id.to_string() == second)
    );

    let Response::Session(destination_inspection) = client
        .request(Request::InspectSession {
            target: destination.session_id.to_string(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(destination_inspection.windows.len(), 2);
    let moved_window = destination_inspection
        .windows
        .iter()
        .find(|window| window.id == transferred.window_id)
        .unwrap();
    assert!(moved_window.active);
    assert_eq!(moved_window.panes.len(), 2);
    for pane in destination_inspection
        .panes
        .iter()
        .filter(|pane| moved_window.panes.contains(&pane.id))
    {
        assert_eq!(pane.session, destination.session_id);
    }

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Capture(capture) = client
            .request(Request::Capture {
                pane: Some(first.clone()),
                session: Some(destination.session_id.to_string()),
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
        if text.contains("window-transfer-marker") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "marker missing after transfer: {text}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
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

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
async fn snapshot_restores_layouts_and_restarts_shells() {
    let (_source_temp, source) = server_client().await;
    let Response::CreatedSession(created) = source
        .request(Request::NewSession {
            label: Some("snapshot-source".into()),
            window_label: Some("main".into()),
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    source
        .request(Request::CreatePane {
            session: Some(session.clone()),
            window: None,
            anchor: None,
            direction: Some(hl_mux::model::SplitDirection::Right),
            ratio: 40,
            new_window: false,
            focus: true,
            spawn: shell_spawn(),
        })
        .await
        .unwrap();
    let Response::Snapshot(snapshot) = source.request(Request::Snapshot).await.unwrap() else {
        panic!("unexpected response");
    };
    assert_eq!(snapshot.version, 1);
    assert_eq!(snapshot.sessions.len(), 1);
    assert_eq!(snapshot.sessions[0].windows[0].panes.len(), 2);

    let (_target_temp, target) = server_client().await;
    target
        .request(Request::Restore {
            snapshot: snapshot.clone(),
        })
        .await
        .unwrap();
    let Response::Session(inspection) = target
        .request(Request::InspectSession {
            target: session.clone(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(inspection.session.label.as_deref(), Some("snapshot-source"));
    assert_eq!(inspection.windows.len(), 1);
    assert_eq!(inspection.panes.len(), 2);

    let pane = created.pane_ids[0].to_string();
    target
        .request(Request::Input {
            pane: pane.clone(),
            session: Some(session.clone()),
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                b"echo snapshot-restored\n",
            ),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Capture(capture) = target
            .request(Request::Capture {
                pane: Some(pane.clone()),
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
        if text.contains("snapshot-restored") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "restored shell did not answer: {text}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn autosave_snapshot_restores_after_server_restart() {
    let (temp, client) = server_client().await;
    let root = temp.path().to_path_buf();
    client
        .request(Request::NewSession {
            label: Some("autosave-source".into()),
            window_label: Some("main".into()),
            spawn: shell_spawn(),
        })
        .await
        .unwrap();
    client.request(Request::ServerStop).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while root.join("server.json").exists() {
        assert!(Instant::now() < deadline, "server did not stop");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let autosave = root.join("autosave.json");
    assert!(autosave.is_file(), "server did not write an autosave");
    let snapshot: hl_mux::model::MuxSnapshot =
        serde_json::from_slice(&std::fs::read(&autosave).unwrap()).unwrap();
    assert!(
        snapshot
            .sessions
            .iter()
            .any(|session| session.label.as_deref() == Some("autosave-source"))
    );

    tokio::spawn(run_server(root.clone(), 100));
    let deadline = Instant::now() + Duration::from_secs(5);
    let restarted = loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            break client;
        }
        assert!(Instant::now() < deadline, "server did not restart");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    restarted
        .request(Request::Restore { snapshot })
        .await
        .unwrap();
    let Response::Sessions(sessions) = restarted.request(Request::ListSessions).await.unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(
        sessions
            .iter()
            .any(|session| session.label.as_deref() == Some("autosave-source"))
    );
}

#[tokio::test]
async fn session_environment_is_inherited_and_snapshotted() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("env".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response")
    };
    let session = created.session_id.to_string();
    let Response::Environment(env) = client
        .request(Request::SessionEnvironment {
            session: Some(session.clone()),
            set: vec!["HL_MUX_ENV_TEST=inherited".into()],
            unset: Vec::new(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response")
    };
    assert_eq!(env, ["HL_MUX_ENV_TEST=inherited"]);
    let spawn = SpawnRequest {
        argv: vec![
            "/bin/sh".into(),
            "-c".into(),
            "printf %s \"$HL_MUX_ENV_TEST\"".into(),
        ],
        cwd: None,
        keep_open: true,
        shell: None,
        shell_none: true,
        interactive: false,
        env: Vec::new(),
        label: None,
    };
    let Response::CreatedPane(pane) = client
        .request(Request::CreatePane {
            session: Some(session.clone()),
            window: None,
            anchor: None,
            direction: Some(hl_mux::model::SplitDirection::Right),
            ratio: 50,
            new_window: false,
            focus: true,
            spawn,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response")
    };
    let pane = pane.pane_ids[0].to_string();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Capture(capture) = client
            .request(Request::Capture {
                pane: Some(pane.clone()),
                session: Some(session.clone()),
                window: None,
                format: hl_mux::model::CaptureFormat::Text,
                trim: true,
                unwrap: false,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response")
        };
        let bytes = base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            &capture.bytes_base64,
        )
        .unwrap();
        if String::from_utf8_lossy(&bytes).contains("inherited") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "pane did not inherit session environment"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let Response::Snapshot(snapshot) = client.request(Request::Snapshot).await.unwrap() else {
        panic!("unexpected response")
    };
    assert!(
        snapshot
            .sessions
            .iter()
            .any(|session| session.env == ["HL_MUX_ENV_TEST=inherited"])
    );
}

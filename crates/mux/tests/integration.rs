use hl_mux::client::MuxClient;
use hl_mux::server::run_server;
use hl_mux::wire::{Request, Response, SpawnRequest};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn command_spawn(command: &str) -> SpawnRequest {
    SpawnRequest {
        argv: vec!["/bin/bash".into(), "-c".into(), command.into()],
        cwd: None,
        keep_open: false,
        shell: None,
        shell_none: true,
        interactive: false,
        env: Vec::new(),
        label: None,
    }
}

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
async fn wait_any_returns_the_first_finished_target() {
    let (_temp, client) = server_client().await;
    let mut panes = Vec::new();
    for (label, command) in [("slow", "sleep 2; exit 7"), ("fast", "sleep 0.1; exit 9")] {
        let spawn = SpawnRequest {
            argv: vec!["/bin/bash".into(), "-c".into(), command.into()],
            cwd: None,
            keep_open: false,
            shell: None,
            shell_none: true,
            interactive: false,
            env: Vec::new(),
            label: Some(label.into()),
        };
        let Response::CreatedSession(created) = client
            .request(Request::NewSession {
                label: Some(label.into()),
                window_label: None,
                spawn,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        panes.push(created.pane_ids[0].clone());
    }
    let started = Instant::now();
    let Response::Wait(result) = client
        .request(Request::WaitAny {
            targets: panes.iter().map(ToString::to_string).collect(),
            session: None,
            timeout_ms: Some(3_000),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(result.target, panes[1].as_str());
    assert_eq!(result.exit_status, Some(9));
    assert!(!result.timed_out);
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn wait_any_window_targets_ignore_unrelated_pane_events() {
    let (_temp, client) = server_client().await;
    let mut windows = Vec::new();
    for label in ["left", "right"] {
        let Response::CreatedSession(created) = client
            .request(Request::NewSession {
                label: Some(label.into()),
                window_label: None,
                spawn: command_spawn("sleep 5"),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        windows.push(created.window_id.to_string());
    }
    client
        .request(Request::NewSession {
            label: Some("unrelated".into()),
            window_label: None,
            spawn: command_spawn("exit 3"),
        })
        .await
        .unwrap();
    let Response::Wait(result) = client
        .request(Request::WaitAny {
            targets: windows,
            session: None,
            timeout_ms: Some(250),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(result.timed_out);
}

#[tokio::test]
async fn wait_any_validates_targets_before_returning_finished_results() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("done".into()),
            window_label: None,
            spawn: command_spawn("exit 4"),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let pane = created.pane_ids[0].to_string();
    client
        .request(Request::Wait {
            target: pane.clone(),
            session: None,
            timeout_ms: Some(2_000),
        })
        .await
        .unwrap();
    let error = client
        .request(Request::WaitAny {
            targets: vec![pane, "missing-target".into()],
            session: None,
            timeout_ms: Some(100),
        })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("missing-target"));
}

#[tokio::test]
async fn wait_reports_session_command_exit_status() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("session-wait".into()),
            window_label: None,
            spawn: command_spawn("sleep 0.2; exit 0"),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let Response::Wait(result) = client
        .request(Request::WaitAny {
            targets: vec![created.session_id.to_string()],
            session: None,
            timeout_ms: Some(3_000),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(result.exit_status, Some(0));
    assert!(!result.timed_out);
}

#[tokio::test]
async fn killed_session_wait_does_not_report_stale_success() {
    let (_temp, client) = server_client().await;
    let client = Arc::new(client);
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("killed".into()),
            window_label: None,
            spawn: command_spawn("sleep 5"),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let mut exited = command_spawn("exit 0");
    exited.keep_open = true;
    client
        .request(Request::CreatePane {
            session: Some(created.session_id.to_string()),
            window: None,
            anchor: None,
            direction: Some(hl_mux::model::SplitDirection::Right),
            ratio: 50,
            new_window: false,
            focus: false,
            spawn: exited,
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let waiter = {
        let client = Arc::clone(&client);
        let session = created.session_id.to_string();
        tokio::spawn(async move {
            client
                .request(Request::WaitAny {
                    targets: vec![session],
                    session: None,
                    timeout_ms: Some(3_000),
                })
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    client
        .request(Request::KillSessions {
            targets: vec![created.session_id.to_string()],
        })
        .await
        .unwrap();
    let Response::Wait(result) = waiter.await.unwrap().unwrap() else {
        panic!("unexpected response");
    };
    assert_eq!(result.exit_status, None);
    assert!(!result.timed_out);
}

#[tokio::test]
async fn wait_all_collects_every_target_in_input_order() {
    let (_temp, client) = server_client().await;
    let mut panes = Vec::new();
    for (label, command) in [("slow", "sleep 0.2; exit 3"), ("fast", "sleep 0.1; exit 0")] {
        let Response::CreatedSession(created) = client
            .request(Request::NewSession {
                label: Some(label.into()),
                window_label: None,
                spawn: command_spawn(command),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        panes.push(created.pane_ids[0].to_string());
    }
    let results = client
        .wait_all(panes.clone(), None, Some(3_000))
        .await
        .unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].target, panes[0]);
    assert_eq!(results[0].exit_status, Some(3));
    assert_eq!(results[1].target, panes[1]);
    assert_eq!(results[1].exit_status, Some(0));
}

#[tokio::test]
async fn wait_all_returns_unknown_target_errors_without_waiting() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("long".into()),
            window_label: None,
            spawn: command_spawn("sleep 5"),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let started = Instant::now();
    let error = client
        .wait_all(
            vec![created.pane_ids[0].to_string(), "missing-target".into()],
            None,
            Some(2_000),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("missing-target"));
    assert!(started.elapsed() < Duration::from_secs(1));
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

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

async fn wait_for_pane_cwd(client: &MuxClient, session: &str, expected: &str) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let Response::Panes(panes) = client
            .request(Request::ListPanes {
                session: Some(session.to_owned()),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        if panes
            .iter()
            .any(|pane| pane.cwd.as_deref() == Some(expected))
        {
            return;
        }
        assert!(Instant::now() < deadline, "OSC 7 cwd was not tracked");
        tokio::time::sleep(Duration::from_millis(25)).await;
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
async fn osc7_tracks_cwd_and_new_panes_inherit_it() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("osc7-it".into()),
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
    let cwd_root = tempfile::tempdir().unwrap();
    let cwd = cwd_root.path().join("osc cwd");
    std::fs::create_dir(&cwd).unwrap();
    let cwd_text = cwd.to_string_lossy().into_owned();
    let uri_path = cwd_text.replace(' ', "%%20");
    client
        .input(
            &pane,
            format!("printf '\\e]7;file://localhost{uri_path}\\a'\n").as_bytes(),
        )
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
        if panes
            .iter()
            .any(|pane| pane.cwd.as_deref() == Some(cwd_text.as_str()))
        {
            break;
        }
        assert!(Instant::now() < deadline, "OSC 7 cwd was not tracked");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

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
    let inherited = split.pane_ids[0].clone();
    let Response::Pane(info) = client
        .request(Request::InspectPane {
            target: inherited.to_string(),
            session: Some(session.clone()),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(info.cwd.as_deref(), Some(cwd_text.as_str()));

    client.input(&inherited, b"pwd\n").await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let Response::Capture(capture) = client
            .request(Request::Capture {
                pane: Some(inherited.to_string()),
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
        if String::from_utf8_lossy(&bytes).contains(&cwd_text) {
            break;
        }
        assert!(Instant::now() < deadline, "new pane did not inherit cwd");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn splitting_an_inactive_window_inherits_that_windows_cwd() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("osc7-window-it".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let first = created.pane_ids[0].clone();
    let root = tempfile::tempdir().unwrap();
    let first_cwd = root.path().join("first");
    let second_cwd = root.path().join("second");
    std::fs::create_dir(&first_cwd).unwrap();
    std::fs::create_dir(&second_cwd).unwrap();
    let first_cwd = first_cwd.to_string_lossy().into_owned();
    let second_cwd = second_cwd.to_string_lossy().into_owned();

    client
        .input(
            &first,
            format!("printf '\\e]7;file://localhost{first_cwd}\\a'\n").as_bytes(),
        )
        .await
        .unwrap();
    wait_for_pane_cwd(&client, &session, &first_cwd).await;

    let Response::CreatedPane(second_window) = client
        .request(Request::CreatePane {
            session: Some(session.clone()),
            window: None,
            anchor: None,
            direction: None,
            ratio: 50,
            new_window: true,
            focus: true,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let second = second_window.pane_ids[0].clone();
    client
        .input(
            &second,
            format!("printf '\\e]7;file://localhost{second_cwd}\\a'\n").as_bytes(),
        )
        .await
        .unwrap();
    wait_for_pane_cwd(&client, &session, &second_cwd).await;

    let Response::CreatedPane(split) = client
        .request(Request::CreatePane {
            session: Some(session.clone()),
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
    let inherited = split.pane_ids[0].clone();
    let Response::Pane(info) = client
        .request(Request::InspectPane {
            target: inherited.to_string(),
            session: Some(session.clone()),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(info.cwd.as_deref(), Some(first_cwd.as_str()));
}

#[tokio::test]
async fn osc133_shell_integration_marks_emit_command_events() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("osc133-it".into()),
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
            b"printf '\\e]133;A\\a\\e]133;B\\a\\e]133;C\\a\\e]133;D;23\\a'\n",
        )
        .await
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut seen = Vec::new();
    while seen.len() < 4 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "missing shell events: {seen:?}");
        let event = tokio::time::timeout(remaining, events.recv())
            .await
            .unwrap()
            .unwrap();
        if event.pane.as_ref() == Some(&pane) && event.kind.starts_with("pane_shell_") {
            if event.kind == "pane_shell_command_finished" {
                assert_eq!(event.data["exit_status"], serde_json::json!(23));
            }
            seen.push(event.kind);
        }
    }
    assert_eq!(
        seen,
        vec![
            "pane_shell_prompt_started",
            "pane_shell_input_started",
            "pane_shell_command_started",
            "pane_shell_command_finished"
        ]
    );
}

#[tokio::test]
async fn bare_osc133_completion_is_suppressed_as_canceled_input() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("osc133-cancel".into()),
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
        .input(&pane, b"printf '\\e]133;D\\a\\e]133;A\\a\\e]133;D;7\\a'\n")
        .await
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut seen = Vec::new();
    while !seen
        .iter()
        .any(|kind| kind == "pane_shell_command_finished")
    {
        assert!(
            Instant::now() < deadline,
            "missing explicit completion: {seen:?}"
        );
        let event = tokio::time::timeout(Duration::from_millis(500), events.recv())
            .await
            .unwrap()
            .unwrap();
        if event.pane.as_ref() == Some(&pane) && event.kind.starts_with("pane_shell_") {
            if event.kind == "pane_shell_command_finished" {
                assert_eq!(event.data["exit_status"], serde_json::json!(7));
            }
            seen.push(event.kind);
        }
    }
    assert_eq!(
        seen,
        vec!["pane_shell_prompt_started", "pane_shell_command_finished"]
    );
}

#[tokio::test]
async fn osc_events_publish_in_parser_order() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("osc-order".into()),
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
            b"printf '\\e]133;C\\a\\e]7;file:///tmp\\a\\e]133;D;0\\a'\n",
        )
        .await
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut seen = Vec::new();
    while seen.len() < 3 {
        assert!(
            Instant::now() < deadline,
            "missing ordered events: {seen:?}"
        );
        let event = tokio::time::timeout(Duration::from_millis(500), events.recv())
            .await
            .unwrap()
            .unwrap();
        if event.pane.as_ref() == Some(&pane)
            && matches!(
                event.kind.as_str(),
                "pane_shell_command_started" | "pane_cwd_changed" | "pane_shell_command_finished"
            )
        {
            seen.push(event.kind);
        }
    }
    assert_eq!(
        seen,
        vec![
            "pane_shell_command_started",
            "pane_cwd_changed",
            "pane_shell_command_finished"
        ]
    );
}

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

fn layout_shape(layout: &hl_mux::model::Layout) -> String {
    match layout {
        hl_mux::model::Layout::Pane(_) => "pane".into(),
        hl_mux::model::Layout::Split {
            axis,
            ratio,
            first,
            second,
        } => format!(
            "{axis:?}:{ratio}({},{})",
            layout_shape(first),
            layout_shape(second)
        ),
    }
}

#[tokio::test]
async fn workspace_export_import_recreates_layout_and_launch_commands() {
    let (temp, client) = server_client().await;
    let root = temp.path().to_path_buf();
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("portable".into()),
            window_label: Some("main".into()),
            spawn: SpawnRequest {
                argv: vec!["/bin/sh".into()],
                cwd: Some("/tmp".into()),
                keep_open: false,
                shell: None,
                shell_none: true,
                interactive: false,
                env: Vec::new(),
                label: Some("root-shell".into()),
            },
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let first = created.pane_ids[0].to_string();
    let Response::CreatedPane(split) = client
        .request(Request::CreatePane {
            session: Some(session.clone()),
            window: None,
            anchor: Some(first.clone()),
            direction: Some(hl_mux::model::SplitDirection::Right),
            ratio: 25,
            new_window: false,
            focus: false,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    client
        .request(Request::CreatePane {
            session: Some(session.clone()),
            window: None,
            anchor: Some(split.pane_ids[0].to_string()),
            direction: Some(hl_mux::model::SplitDirection::Below),
            ratio: 40,
            new_window: false,
            focus: false,
            spawn: shell_spawn(),
        })
        .await
        .unwrap();

    let export_path = temp.path().join("workspace.json");
    hl_mux::cli::run_mux(
        root.clone(),
        hl_mux::cli::MuxCommand::Workspace {
            command: hl_mux::cli::WorkspaceCommand::Export {
                session: Some(session.clone()),
                output: Some(export_path.clone()),
            },
        },
    )
    .await
    .unwrap();
    hl_mux::cli::run_mux(
        root,
        hl_mux::cli::MuxCommand::Workspace {
            command: hl_mux::cli::WorkspaceCommand::Import {
                file: export_path,
                label_prefix: Some("copy-".into()),
            },
        },
    )
    .await
    .unwrap();

    let Response::Sessions(sessions) = client.request(Request::ListSessions).await.unwrap() else {
        panic!("unexpected response");
    };
    assert_eq!(sessions.len(), 2);
    let copied = sessions
        .iter()
        .find(|session| session.label.as_deref() == Some("copy-portable"))
        .unwrap();
    let Response::Session(inspection) = client
        .request(Request::InspectSession {
            target: copied.id.to_string(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let Response::Session(original) = client
        .request(Request::InspectSession {
            target: session.clone(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(inspection.panes.len(), 3);
    assert_eq!(
        layout_shape(inspection.windows[0].layout.as_ref().unwrap()),
        layout_shape(original.windows[0].layout.as_ref().unwrap())
    );
    let root_shell = inspection
        .panes
        .iter()
        .find(|pane| pane.label.as_deref() == Some("root-shell"))
        .unwrap();
    assert_eq!(root_shell.cwd.as_deref(), Some("/tmp"));
    assert_eq!(root_shell.command, vec!["/bin/sh"]);
}

#[tokio::test]
async fn clone_session_recreates_layout_and_launch_metadata() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("source".into()),
            window_label: Some("main".into()),
            spawn: SpawnRequest {
                argv: vec!["/bin/sh".into()],
                cwd: Some("/tmp".into()),
                keep_open: false,
                shell: None,
                shell_none: true,
                interactive: false,
                env: vec!["CLONE_TEST=value".into()],
                label: Some("root".into()),
            },
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let source = created.session_id.to_string();
    client
        .request(Request::CreatePane {
            session: Some(source.clone()),
            window: None,
            anchor: Some(created.pane_ids[0].to_string()),
            direction: Some(hl_mux::model::SplitDirection::Right),
            ratio: 30,
            new_window: false,
            focus: true,
            spawn: shell_spawn(),
        })
        .await
        .unwrap();

    let Response::CreatedSession(cloned) = client
        .request(Request::CloneSession {
            target: source.clone(),
            label: Some("copy".into()),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_ne!(cloned.session_id.to_string(), source);

    let Response::Session(copy) = client
        .request(Request::InspectSession {
            target: cloned.session_id.to_string(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let Response::Session(original) = client
        .request(Request::InspectSession {
            target: source.clone(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(copy.session.label.as_deref(), Some("copy"));
    assert_eq!(copy.panes.len(), 2);
    assert_eq!(
        layout_shape(copy.windows[0].layout.as_ref().unwrap()),
        layout_shape(original.windows[0].layout.as_ref().unwrap())
    );
    let root = copy
        .panes
        .iter()
        .find(|pane| pane.label.as_deref() == Some("root"))
        .unwrap();
    let launch = root.launch.as_ref().unwrap();
    assert_eq!(launch.cwd.as_deref(), Some("/tmp"));
    assert_eq!(launch.env, vec!["CLONE_TEST=value"]);
}

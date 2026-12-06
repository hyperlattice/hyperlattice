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
async fn search_uses_original_width_of_narrowed_scrollback() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("narrow-search".into()),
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
    let marker = format!("{}narrow-end", "n".repeat(70));
    let command = format!("printf '{marker}\n'; for i in $(seq 1 40); do echo fill-$i; done\n");
    client
        .request(Request::Input {
            pane: pane.clone(),
            session: Some(session.clone()),
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                command.as_bytes(),
            ),
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    client
        .request(Request::AttachResize {
            session: session.clone(),
            rows: 24,
            cols: 20,
        })
        .await
        .unwrap();
    let query = format!("{}narrow-end", "n".repeat(20));
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let Response::SearchResults(matches) = client
            .request(Request::Search {
                pattern: query.clone(),
                pane: Some(pane.clone()),
                session: Some(session.clone()),
                all_sessions: false,
                case_sensitive: true,
                limit: 10,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        if matches.iter().any(|result| result.text.contains(&query)) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "search missed wide archived scrollback"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[test]
fn full_scrollback_rows_use_primary_grid_in_alternate_screen() {
    let mut parser = vt100::Parser::new(1, 10, 10);
    parser.process(b"marker\n");
    parser.process(b"\x1b[?1049h");
    assert!(parser.screen().alternate_screen());
    let rows = parser
        .screen()
        .scrollback_rows_full_detailed()
        .collect::<Vec<_>>();
    assert!(rows.iter().any(|(row, _)| row.contains("marker")));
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
async fn search_finds_matches_across_wrapped_scrollback() {
    let (_temp, client) = server_client().await;
    let marker = format!("{}{}", "m".repeat(100), "search-end");
    let spawn = SpawnRequest {
        argv: vec![
            "/bin/bash".into(),
            "-c".into(),
            format!("printf '{marker}'"),
        ],
        cwd: None,
        keep_open: true,
        shell: None,
        shell_none: true,
        interactive: false,
        env: Vec::new(),
        label: Some("searchable".into()),
    };
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("search".into()),
            window_label: None,
            spawn,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let query = format!("{}{}", "m".repeat(15), "search-end");
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let Response::SearchResults(matches) = client
            .request(Request::Search {
                pattern: query.clone(),
                pane: None,
                session: Some(session.clone()),
                all_sessions: false,
                case_sensitive: true,
                limit: 10,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        if let Some(result) = matches.first() {
            assert_eq!(result.pane, created.pane_ids[0]);
            assert!(result.text.contains(&query));
            assert!(result.text.len() > 80);
            break;
        }
        assert!(Instant::now() < deadline, "search did not find output");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

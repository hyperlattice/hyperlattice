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
async fn clients_can_be_listed_and_closed() {
    let (temp, client) = server_client().await;
    let other = MuxClient::connect_root(temp.path(), false).await.unwrap();
    let Response::Clients(clients) = client.request(Request::ListClients).await.unwrap() else {
        panic!("unexpected response");
    };
    assert!(clients.len() >= 2);
    assert!(
        clients
            .iter()
            .all(|client| client.client == "hyperlattice-cli")
    );
    let target = other.client_id().to_string();
    let mut connection = other.connection();
    connection.borrow_and_update();
    assert!(clients.iter().any(|client| client.id == target));
    client
        .request(Request::CloseClient {
            target: target.clone(),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Clients(clients) = client.request(Request::ListClients).await.unwrap() else {
            panic!("unexpected response");
        };
        if !clients.iter().any(|client| client.id == target) {
            break;
        }
        assert!(Instant::now() < deadline, "client did not disconnect");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !*connection.borrow_and_update(),
        "client still reports connected"
    );
    drop(other);
}

#[tokio::test]
async fn client_listing_shows_attached_session() {
    let (temp, client) = server_client().await;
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
    let other = MuxClient::connect_root(temp.path(), false).await.unwrap();
    other
        .request(Request::Attach {
            session: created.session_id.to_string(),
            rows: 24,
            cols: 80,
            exclusive: false,
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Clients(clients) = client.request(Request::ListClients).await.unwrap() else {
            panic!("unexpected response");
        };
        if clients.iter().any(|client| {
            client.id == other.client_id() && client.session == Some(created.session_id.clone())
        }) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "attached session was not registered"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn exclusive_attach_disconnects_other_session_clients() {
    let (temp, client) = server_client().await;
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
    let first = MuxClient::connect_root(temp.path(), false).await.unwrap();
    first
        .request(Request::Attach {
            session: session.clone(),
            rows: 24,
            cols: 80,
            exclusive: false,
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Clients(clients) = client.request(Request::ListClients).await.unwrap() else {
            panic!("unexpected response");
        };
        if clients.iter().any(|client| {
            client.id == first.client_id() && client.session == Some(created.session_id.clone())
        }) {
            break;
        }
        assert!(Instant::now() < deadline, "first attach was not registered");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let second = MuxClient::connect_root(temp.path(), false).await.unwrap();
    second
        .request(Request::Attach {
            session,
            rows: 24,
            cols: 80,
            exclusive: true,
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Clients(clients) = client.request(Request::ListClients).await.unwrap() else {
            panic!("unexpected response");
        };
        let first_connected = clients.iter().any(|client| client.id == first.client_id());
        let second_connected = clients.iter().any(|client| client.id == second.client_id());
        if !first_connected && second_connected {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "exclusive attach did not disconnect only the first client"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

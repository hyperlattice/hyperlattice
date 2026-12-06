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
async fn shared_clipboard_round_trips_binary_bytes() {
    let (_temp, client) = server_client().await;
    let bytes = b"shared\x00clipboard\xffbytes";
    client
        .request(Request::ClipboardSet {
            bytes_base64: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes),
        })
        .await
        .unwrap();
    let Response::Clipboard(contents) = client.request(Request::ClipboardGet).await.unwrap() else {
        panic!("unexpected response");
    };
    assert_eq!(contents.len, bytes.len());
    assert_eq!(
        base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            contents.bytes_base64
        )
        .unwrap(),
        bytes
    );
    client.request(Request::ClipboardClear).await.unwrap();
    let Response::Clipboard(contents) = client.request(Request::ClipboardGet).await.unwrap() else {
        panic!("unexpected response");
    };
    assert_eq!(contents.len, 0);
}

#[tokio::test]
async fn osc52_copy_updates_the_shared_clipboard() {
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
    let session = created.session_id.to_string();
    let pane = created.pane_ids[0].to_string();
    let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b"from-pane");
    let command = format!("printf '\\033]52;c;{encoded}\\007'\n");
    client
        .request(Request::Input {
            pane,
            session: Some(session),
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                command.as_bytes(),
            ),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let Response::Clipboard(contents) = client.request(Request::ClipboardGet).await.unwrap()
        else {
            panic!("unexpected response");
        };
        if contents.len != 0 {
            assert_eq!(
                base64::Engine::decode(
                    &base64::engine::general_purpose::STANDARD,
                    contents.bytes_base64
                )
                .unwrap(),
                b"from-pane"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "OSC52 copy did not reach the clipboard"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn osc52_paste_returns_the_shared_clipboard_to_the_pane() {
    let (_temp, client) = server_client().await;
    client
        .request(Request::ClipboardSet {
            bytes_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                b"paste-me",
            ),
        })
        .await
        .unwrap();
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("clipboard-paste".into()),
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
    let command = concat!(
        "python3 -c 'import os,termios,tty,select; ",
        "old=termios.tcgetattr(0); tty.setraw(0); ",
        "os.write(1,b\"\\x1b]52;c;?\\x07\"); ",
        "data=os.read(0,4096) if select.select([0],[],[],2)[0] else b\"\"; ",
        "termios.tcsetattr(0,termios.TCSADRAIN,old); print(data.hex())'\n"
    );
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
    let clipboard = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b"paste-me");
    let expected = format!("\x1b]52;c;{clipboard}\x07");
    let deadline = Instant::now() + Duration::from_secs(4);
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
            panic!("unexpected response");
        };
        let bytes = base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            &capture.bytes_base64,
        )
        .unwrap();
        let text = String::from_utf8_lossy(&bytes);
        let matched = text.split_whitespace().any(|word| {
            word.len() % 2 == 0
                && word.bytes().all(|byte| byte.is_ascii_hexdigit())
                && hex_decoded(word) == expected.as_bytes()
        });
        if matched {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "pane did not receive clipboard paste; capture: {text}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn hex_decoded(value: &str) -> Vec<u8> {
    (0..value.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&value[index..index + 2], 16).unwrap())
        .collect()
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

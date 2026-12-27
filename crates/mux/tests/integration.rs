use base64::Engine as _;
use hl_mux::client::MuxClient;
use hl_mux::server::{
    ListenOptions, ResizePolicy, run_server, run_server_with_idle_timeout,
    run_server_with_idle_timeout_and_event_journal,
};
use hl_mux::wire::{Request, Response, SpawnRequest};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tempfile::TempDir;

// Input sent to a shell ends in `\r`: Windows consoles only submit a line on a carriage
// return, and Unix terminals translate it to a newline.
fn exit_argv(code: i32) -> Vec<String> {
    if cfg!(windows) {
        vec!["cmd.exe".into(), "/C".into(), format!("exit {code}")]
    } else {
        vec!["/bin/bash".into(), "-lc".into(), format!("exit {code}")]
    }
}

fn sleep_argv(seconds: u32) -> Vec<String> {
    let seconds = seconds.to_string();
    if cfg!(windows) {
        ["ping", "-n", &seconds, "127.0.0.1"]
            .map(str::to_owned)
            .to_vec()
    } else {
        vec!["/bin/sleep".into(), seconds]
    }
}

fn shell_spawn() -> SpawnRequest {
    SpawnRequest {
        argv: vec![
            if cfg!(windows) {
                "cmd.exe"
            } else {
                "/bin/bash"
            }
            .into(),
        ],
        cwd: None,
        keep_open: false,
        resume: false,
        shell: None,
        shell_none: true,
        interactive: false,
        env: Vec::new(),
        label: None,
        scrollback: None,
        rows: None,
        cols: None,
        stream_output: false,
    }
}

fn quiet_spawn() -> SpawnRequest {
    SpawnRequest {
        argv: sleep_argv(60),
        ..shell_spawn()
    }
}

async fn catchup_stream_output(
    client: &MuxClient,
    session: &str,
    pane: &str,
    since: u64,
    streamed: &mut Vec<u8>,
) -> u64 {
    let Response::Capture(catchup) = client
        .request(Request::StreamPane {
            pane: pane.into(),
            session: Some(session.into()),
            compressed: true,
            since_output_offset: Some(since),
            after: None,
            require_unwatched: false,
            rows: None,
            cols: None,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected catchup response");
    };
    assert!(catchup.output_delta, "catchup was not incremental");
    assert!(
        !catchup.scrollback_complete,
        "incremental catchup must not be treated as a complete scrollback replay"
    );
    let bytes = catchup.decode_bytes().unwrap();
    let end = catchup.output_offset.unwrap();
    assert_eq!(bytes.len() as u64, end - since);
    streamed.extend_from_slice(&bytes);
    end
}

fn append_stream_overlap(
    streamed: &mut Vec<u8>,
    next_offset: &mut u64,
    offset: u64,
    bytes: &[u8],
) -> bool {
    let end = offset + bytes.len() as u64;
    if end <= *next_offset {
        return false;
    }
    assert!(
        offset <= *next_offset,
        "stream output offset gap after catchup: chunk={offset} next={}",
        *next_offset
    );
    let overlap = usize::try_from(*next_offset - offset).unwrap();
    streamed.extend_from_slice(&bytes[overlap..]);
    *next_offset = end;
    true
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

async fn server_client_with_idle_timeout(idle_timeout: Duration) -> (TempDir, MuxClient) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    tokio::spawn(run_server_with_idle_timeout(
        root.clone(),
        100,
        ListenOptions::default(),
        idle_timeout,
    ));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            return (temp, client);
        }
        assert!(Instant::now() < deadline, "server did not start");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn server_client_with_listen(listen: ListenOptions) -> (TempDir, PathBuf, MuxClient) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    tokio::spawn(run_server_with_idle_timeout(
        root.clone(),
        100,
        listen,
        Duration::from_millis(30_000),
    ));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            return (temp, root, client);
        }
        assert!(Instant::now() < deadline, "server did not start");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn sized_stream_spawn(rows: u16, cols: u16) -> SpawnRequest {
    SpawnRequest {
        rows: Some(rows),
        cols: Some(cols),
        stream_output: true,
        ..quiet_spawn()
    }
}

async fn pane_size(client: &MuxClient, session: &str, pane: &str) -> (u16, u16) {
    let Response::Pane(info) = client
        .request(Request::InspectPane {
            target: pane.into(),
            session: Some(session.into()),
            since_revision: None,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected pane response");
    };
    (info.rows, info.cols)
}

#[tokio::test]
async fn interactive_attach_empty_target_uses_the_sole_session() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: None,
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response")
    };
    let Response::Attach(accepted) = client
        .request(Request::Attach {
            session: String::new(),
            rows: 24,
            cols: 80,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected attach response")
    };
    assert_eq!(accepted.session, created.session_id);
}

#[tokio::test]
async fn stream_attach_empty_target_uses_the_sole_sessions_active_pane() {
    let (_temp, client) = server_client().await;
    assert!(client.supports_capability(hl_mux::wire::CAPABILITY_STREAM_ATTACH));
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: None,
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response")
    };
    let Response::Capture(capture) = client
        .request(Request::StreamPane {
            pane: String::new(),
            session: None,
            rows: Some(24),
            cols: Some(80),
            compressed: false,
            since_output_offset: None,
            after: None,
            require_unwatched: false,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected stream response")
    };
    assert_eq!(capture.pane, created.pane_ids[0]);
}

#[tokio::test]
async fn exclusive_stream_rejects_a_watched_pane_until_the_watcher_detaches() {
    let (temp, first) = server_client().await;
    assert!(first.supports_capability(hl_mux::wire::CAPABILITY_STREAM_EXCLUSIVE));
    let Response::CreatedSession(created) = first
        .request(Request::NewSession {
            label: Some("exclusive-stream".into()),
            window_label: None,
            spawn: quiet_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response")
    };
    let session = created.session_id.to_string();
    let pane = created.pane_ids[0].to_string();
    async fn stream(
        client: &MuxClient,
        pane: &str,
        session: &str,
        require_unwatched: bool,
        rows: Option<u16>,
        cols: Option<u16>,
    ) -> eyre::Result<Response> {
        client
            .request(Request::StreamPane {
                pane: pane.into(),
                session: Some(session.into()),
                rows,
                cols,
                compressed: false,
                since_output_offset: None,
                after: None,
                require_unwatched,
            })
            .await
    }
    assert!(matches!(
        stream(&first, &pane, &session, false, Some(31), Some(101))
            .await
            .unwrap(),
        Response::Capture(_)
    ));

    let second = MuxClient::connect_root(temp.path(), false).await.unwrap();
    let error = stream(&second, &pane, &session, true, Some(10), Some(40))
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("pane already has output subscribers"),
        "unexpected exclusive-stream error: {error}"
    );
    let Response::Pane(info) = second
        .request(Request::InspectPane {
            target: pane.clone(),
            session: Some(session.clone()),
            since_revision: None,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected inspect response")
    };
    assert_eq!((info.rows, info.cols), (31, 101));

    first.detach().await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if matches!(
            stream(&second, &pane, &session, true, Some(10), Some(40)).await,
            Ok(Response::Capture(_))
        ) {
            break;
        }
        assert!(Instant::now() < deadline, "watcher did not detach");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let Response::Pane(info) = second
        .request(Request::InspectPane {
            target: pane,
            session: Some(session),
            since_revision: None,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected inspect response")
    };
    assert_eq!((info.rows, info.cols), (10, 40));
}

#[tokio::test]
async fn smallest_resize_policy_uses_the_smallest_attached_client() {
    let listen = ListenOptions {
        resize_policy: ResizePolicy::Smallest,
        ..ListenOptions::default()
    };
    let (_temp, root, first) = server_client_with_listen(listen).await;
    let second = MuxClient::connect_root(&root, false).await.unwrap();
    let Response::CreatedSession(created) = first
        .request(Request::NewSession {
            label: Some("smallest-resize".into()),
            window_label: None,
            spawn: sized_stream_spawn(40, 120),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let pane = created.pane_ids[0].to_string();
    assert_eq!(pane_size(&first, &session, &pane).await, (40, 120));

    let Response::Capture(_) = second
        .request(Request::StreamPane {
            pane: pane.clone(),
            session: Some(session.clone()),
            rows: Some(20),
            cols: Some(80),
            compressed: false,
            since_output_offset: None,
            after: None,
            require_unwatched: false,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected stream response");
    };
    assert_eq!(pane_size(&first, &session, &pane).await, (20, 80));

    first
        .request(Request::ResizePane {
            pane: pane.clone(),
            session: Some(session.clone()),
            rows: 30,
            cols: 100,
        })
        .await
        .unwrap();
    assert_eq!(pane_size(&first, &session, &pane).await, (20, 80));

    second.detach().await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if pane_size(&first, &session, &pane).await == (30, 100) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "smallest viewport did not grow after the small client disconnected"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn smallest_resize_policy_keeps_stream_sizes_across_resync_subscriptions() {
    let listen = ListenOptions {
        resize_policy: ResizePolicy::Smallest,
        ..ListenOptions::default()
    };
    let (_temp, root, first) = server_client_with_listen(listen).await;
    let second = MuxClient::connect_root(&root, false).await.unwrap();
    let Response::CreatedSession(created) = first
        .request(Request::NewSession {
            label: Some("smallest-resync".into()),
            window_label: None,
            spawn: sized_stream_spawn(40, 120),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let pane = created.pane_ids[0].to_string();
    let Response::Capture(_) = second
        .request(Request::StreamPane {
            pane: pane.clone(),
            session: Some(session.clone()),
            rows: Some(20),
            cols: Some(80),
            compressed: false,
            since_output_offset: None,
            after: None,
            require_unwatched: false,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected stream response");
    };
    assert_eq!(pane_size(&first, &session, &pane).await, (20, 80));

    let Response::Capture(_) = second
        .request(Request::StreamPane {
            pane: pane.clone(),
            session: Some(session.clone()),
            rows: None,
            cols: None,
            compressed: false,
            since_output_offset: None,
            after: None,
            require_unwatched: false,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected resync response");
    };
    first
        .request(Request::ResizePane {
            pane: pane.clone(),
            session: Some(session.clone()),
            rows: 30,
            cols: 100,
        })
        .await
        .unwrap();
    assert_eq!(pane_size(&first, &session, &pane).await, (20, 80));
}

#[tokio::test]
async fn active_client_resize_policy_uses_the_latest_attached_client() {
    let (_temp, root, first) = server_client_with_listen(ListenOptions::default()).await;
    let second = MuxClient::connect_root(&root, false).await.unwrap();
    let Response::CreatedSession(created) = first
        .request(Request::NewSession {
            label: Some("active-attach".into()),
            window_label: None,
            spawn: quiet_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let pane = created.pane_ids[0].to_string();
    let Response::Attach(_) = first
        .request(Request::Attach {
            session: session.clone(),
            rows: 40,
            cols: 120,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected attach response");
    };
    let Response::Attach(_) = second
        .request(Request::Attach {
            session: session.clone(),
            rows: 20,
            cols: 80,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected attach response");
    };
    assert_eq!(pane_size(&first, &session, &pane).await, (20, 80));
    second
        .request(Request::AttachResize {
            session: session.clone(),
            rows: 30,
            cols: 100,
        })
        .await
        .unwrap();
    assert_eq!(pane_size(&first, &session, &pane).await, (30, 100));
}

#[tokio::test]
async fn smallest_resize_policy_applies_to_interactive_attach_clients() {
    let listen = ListenOptions {
        resize_policy: ResizePolicy::Smallest,
        ..ListenOptions::default()
    };
    let (_temp, root, first) = server_client_with_listen(listen).await;
    let second = MuxClient::connect_root(&root, false).await.unwrap();
    let Response::CreatedSession(created) = first
        .request(Request::NewSession {
            label: Some("smallest-attach".into()),
            window_label: None,
            spawn: quiet_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let pane = created.pane_ids[0].to_string();
    let Response::Attach(_) = first
        .request(Request::Attach {
            session: session.clone(),
            rows: 40,
            cols: 120,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected attach response");
    };
    assert_eq!(pane_size(&first, &session, &pane).await, (40, 120));

    let Response::Attach(_) = second
        .request(Request::Attach {
            session: session.clone(),
            rows: 20,
            cols: 80,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected attach response");
    };
    assert_eq!(pane_size(&first, &session, &pane).await, (20, 80));

    first
        .request(Request::AttachResize {
            session: session.clone(),
            rows: 30,
            cols: 100,
        })
        .await
        .unwrap();
    assert_eq!(pane_size(&first, &session, &pane).await, (20, 80));

    second.detach().await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if pane_size(&first, &session, &pane).await == (30, 100) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "attached viewport did not grow after the small client disconnected"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn fixed_resize_policy_keeps_the_first_attached_viewport() {
    let listen = ListenOptions {
        resize_policy: ResizePolicy::Fixed,
        ..ListenOptions::default()
    };
    let (_temp, root, first) = server_client_with_listen(listen).await;
    let second = MuxClient::connect_root(&root, false).await.unwrap();
    let Response::CreatedSession(created) = first
        .request(Request::NewSession {
            label: Some("fixed-attach".into()),
            window_label: None,
            spawn: quiet_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let pane = created.pane_ids[0].to_string();
    let Response::Attach(_) = first
        .request(Request::Attach {
            session: session.clone(),
            rows: 40,
            cols: 120,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected attach response");
    };
    assert_eq!(pane_size(&first, &session, &pane).await, (40, 120));

    let Response::Attach(_) = second
        .request(Request::Attach {
            session: session.clone(),
            rows: 20,
            cols: 80,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected attach response");
    };
    assert_eq!(pane_size(&first, &session, &pane).await, (40, 120));
}

#[tokio::test]
async fn fixed_resize_policy_keeps_the_server_viewport() {
    let listen = ListenOptions {
        resize_policy: ResizePolicy::Fixed,
        ..ListenOptions::default()
    };
    let (_temp, root, first) = server_client_with_listen(listen).await;
    let second = MuxClient::connect_root(&root, false).await.unwrap();
    let Response::CreatedSession(created) = first
        .request(Request::NewSession {
            label: Some("fixed-resize".into()),
            window_label: None,
            spawn: sized_stream_spawn(40, 120),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let pane = created.pane_ids[0].to_string();

    let Response::Capture(_) = second
        .request(Request::StreamPane {
            pane: pane.clone(),
            session: Some(session.clone()),
            rows: Some(20),
            cols: Some(80),
            compressed: false,
            since_output_offset: None,
            after: None,
            require_unwatched: false,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected stream response");
    };
    assert_eq!(pane_size(&first, &session, &pane).await, (40, 120));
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
        .input(&pane, b"echo direct-input-ok\r")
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
                since_revision: None,
                lines: None,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        let bytes = capture.decode_bytes().unwrap();
        let text = String::from_utf8_lossy(&bytes);
        if text.contains("direct-input-ok") {
            break;
        }
        assert!(Instant::now() < deadline, "capture missing output: {text}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn input_to_unknown_pane_is_rejected() {
    let (_temp, client) = server_client().await;
    let error = client
        .input_reliable(&hl_mux::model::PaneId::new(), b"x", Duration::from_secs(5))
        .await
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<hl_mux::client::InputDeliveryError>(),
        Some(&hl_mux::client::InputDeliveryError::Rejected)
    );
}

#[tokio::test]
async fn compressed_input_frames_reach_panes() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("compressed-input".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let pane = created.pane_ids[0].clone();
    let mut input = b"echo compressed-input-ok # ".to_vec();
    input.extend_from_slice(&[b'x'; 128]);
    input.push(b'\r');
    client
        .input_reliable(&pane, &input, Duration::from_secs(5))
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
                since_revision: None,
                lines: None,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        let bytes = capture.decode_bytes().unwrap();
        let text = String::from_utf8_lossy(&bytes);
        if text.contains("compressed-input-ok") {
            break;
        }
        assert!(Instant::now() < deadline, "capture missing output: {text}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "runs a python3 terminal script")]
async fn binary_capture_transport_preserves_large_compressed_baselines() {
    let (_temp, client) = server_client().await;
    let mut spawn = shell_spawn();
    spawn.argv = vec![
        "python3".into(),
        "-c".into(),
        "import sys;sys.stdout.write(''.join('worker-%02d request id=%08x duration=%dms status=%s\\n' % (i%32,(i*1103515245+12345)&0xffffffff,8+i%97,'retry' if i%11==0 else 'ok') for i in range(512)))".into(),
    ];
    spawn.keep_open = true;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("binary-capture".into()),
            window_label: None,
            spawn,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let pane = created.pane_ids[0].clone();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Capture(capture) = client
            .request(Request::Capture {
                pane: Some(pane.to_string()),
                session: Some(created.session_id.to_string()),
                window: None,
                format: hl_mux::model::CaptureFormat::Vt,
                trim: false,
                unwrap: false,
                since_revision: None,
                lines: None,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        if String::from_utf8_lossy(&capture.decode_bytes().unwrap()).contains("worker-00") {
            break;
        }
        assert!(Instant::now() < deadline, "missing binary capture output");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let Response::Capture(baseline) = client
        .request(Request::StreamPane {
            pane: pane.to_string(),
            session: Some(created.session_id.to_string()),
            rows: None,
            cols: None,
            compressed: true,
            since_output_offset: None,
            after: None,
            require_unwatched: false,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(
        baseline.binary,
        "large capture did not use binary transport"
    );
    assert!(baseline.bytes_base64.is_empty());
    assert!(baseline.binary_bytes.is_some());
    assert!(matches!(baseline.encoding.as_deref(), Some("lz4" | "zstd")));
    let decoded = baseline.decode_bytes().unwrap();
    assert!(String::from_utf8_lossy(&decoded).contains("worker-00"));
    let json = serde_json::to_value(&baseline).unwrap();
    assert!(
        json["bytes_base64"]
            .as_str()
            .is_some_and(|encoded| !encoded.is_empty()),
        "binary captures should still serialize capture bytes as base64"
    );
}

// Pane revisions include output bytes. Wait for startup output and then block
// on input so neither a shell prompt nor a periodic ping can change the revision.
async fn revision_fixture(client: &MuxClient, label: Option<&str>) -> hl_mux::wire::CreatedSession {
    let mut spawn = shell_spawn();
    spawn.argv = if cfg!(windows) {
        [
            "cmd.exe",
            "/d",
            "/q",
            "/c",
            "set",
            "/p",
            "mux=revision-ready",
        ]
        .map(str::to_owned)
        .to_vec()
    } else {
        ["/bin/sh", "-c", "printf revision-ready; read value"]
            .map(str::to_owned)
            .to_vec()
    };
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: label.map(str::to_owned),
            window_label: None,
            spawn,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    capture_contains(
        client,
        created.session_id.as_str(),
        created.pane_ids[0].as_str(),
        "revision-ready",
    )
    .await;
    created
}

#[tokio::test]
async fn conditional_session_inspection_skips_unchanged_payloads() {
    let (_temp, client) = server_client().await;
    let created = revision_fixture(&client, Some("conditional-inspection")).await;
    let session = created.session_id.to_string();
    let pane = created.pane_ids[0].clone();

    let Response::ServerStatus(status) = client.request(Request::ServerStatus).await.unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(
        status
            .capabilities
            .iter()
            .any(|capability| capability == "conditional_session_inspection")
    );

    let Response::SessionInspection(first) = client
        .request(Request::InspectSession {
            target: session.clone(),
            since_revision: Some(0),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(!first.unchanged);
    assert!(first.inspection.is_some());

    let Response::SessionInspection(unchanged) = client
        .request(Request::InspectSession {
            target: session.clone(),
            since_revision: Some(first.revision),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(unchanged.unchanged);
    assert!(unchanged.inspection.is_none());
    assert_eq!(unchanged.revision, first.revision);

    client
        .request(Request::SetPaneInputLock {
            pane: Some(pane.to_string()),
            session: Some(session.clone()),
            locked: true,
        })
        .await
        .unwrap();
    let Response::SessionInspection(changed) = client
        .request(Request::InspectSession {
            target: session,
            since_revision: Some(first.revision),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(!changed.unchanged);
    let inspection = changed.inspection.unwrap();
    assert!(inspection.panes[0].input_locked);
    assert_ne!(changed.revision, first.revision);
}

#[tokio::test]
async fn conditional_session_lists_skip_unchanged_payloads() {
    let (_temp, client) = server_client().await;
    assert!(client.supports_capability(hl_mux::wire::CAPABILITY_CONDITIONAL_SESSION_LISTS));
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("conditional-session-list".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();

    let Response::ServerStatus(status) = client.request(Request::ServerStatus).await.unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(
        status
            .capabilities
            .iter()
            .any(|capability| capability == "conditional_session_lists")
    );

    let Response::SessionList(first) = client
        .request(Request::ListSessionsConditional { since_revision: 0 })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(!first.unchanged);
    assert_eq!(first.sessions.len(), 1);

    client
        .request(Request::AttachResize {
            session: session.clone(),
            rows: 30,
            cols: 100,
        })
        .await
        .unwrap();
    let Response::SessionList(unchanged) = client
        .request(Request::ListSessionsConditional {
            since_revision: first.revision,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(unchanged.unchanged);
    assert!(unchanged.sessions.is_empty());
    assert_eq!(unchanged.revision, first.revision);
    assert_eq!(first.sessions[0].pane_ids.len(), 1);

    let Response::CreatedPane(created_pane) = client
        .request(Request::CreatePane {
            session: Some(session.clone()),
            window: None,
            anchor: None,
            direction: None,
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
    let Response::SessionList(pane_changed) = client
        .request(Request::ListSessionsConditional {
            since_revision: first.revision,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(!pane_changed.unchanged);
    assert_eq!(pane_changed.sessions[0].pane_ids.len(), 2);
    assert!(
        pane_changed.sessions[0]
            .pane_ids
            .iter()
            .any(|pane| Some(pane) == created_pane.pane_ids.first())
    );

    client
        .request(Request::Rename {
            target: session,
            session: None,
            kind: Some("session".into()),
            label: Some("renamed-session".into()),
        })
        .await
        .unwrap();
    let Response::SessionList(changed) = client
        .request(Request::ListSessionsConditional {
            since_revision: first.revision,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(!changed.unchanged);
    assert_eq!(
        changed.sessions[0].label.as_deref(),
        Some("renamed-session")
    );
    assert_ne!(changed.revision, first.revision);
}

#[tokio::test]
async fn conditional_window_lists_skip_unchanged_payloads() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("conditional-window-list".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();

    let Response::WindowList(first) = client
        .request(Request::ListWindows {
            session: Some(session.clone()),
            since_revision: Some(0),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(!first.unchanged);
    assert_eq!(first.windows.len(), 1);

    let Response::WindowList(unchanged) = client
        .request(Request::ListWindows {
            session: Some(session.clone()),
            since_revision: Some(first.revision),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(unchanged.unchanged);
    assert!(unchanged.windows.is_empty());
    assert_eq!(unchanged.revision, first.revision);

    client
        .request(Request::AttachResize {
            session: session.clone(),
            rows: 30,
            cols: 100,
        })
        .await
        .unwrap();
    let Response::WindowList(after_resize) = client
        .request(Request::ListWindows {
            session: Some(session.clone()),
            since_revision: Some(first.revision),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(after_resize.unchanged);
    assert_eq!(after_resize.revision, first.revision);

    client
        .request(Request::Rename {
            target: created.window_id.to_string(),
            session: Some(session.clone()),
            kind: Some("window".into()),
            label: Some("renamed-window".into()),
        })
        .await
        .unwrap();
    let Response::WindowList(changed) = client
        .request(Request::ListWindows {
            session: Some(session),
            since_revision: Some(first.revision),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(!changed.unchanged);
    assert_eq!(changed.windows[0].label.as_deref(), Some("renamed-window"));
    assert_ne!(changed.revision, first.revision);
}

#[tokio::test]
async fn conditional_pane_lists_skip_unchanged_payloads() {
    let (_temp, client) = server_client().await;
    let created = revision_fixture(&client, Some("conditional-pane-list")).await;
    let session = created.session_id.to_string();
    let pane = created.pane_ids[0].clone();

    let Response::PaneList(first) = client
        .request(Request::ListPanes {
            session: Some(session.clone()),
            since_revision: Some(0),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(!first.unchanged);
    assert_eq!(first.panes.len(), 1);
    assert_ne!(first.revision, 0);

    let Response::PaneList(unchanged) = client
        .request(Request::ListPanes {
            session: Some(session.clone()),
            since_revision: Some(first.revision),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(unchanged.unchanged);
    assert!(unchanged.panes.is_empty());
    assert_eq!(unchanged.revision, first.revision);

    client
        .request(Request::SetPaneInputLock {
            pane: Some(pane.to_string()),
            session: Some(session.clone()),
            locked: true,
        })
        .await
        .unwrap();
    let Response::PaneList(changed) = client
        .request(Request::ListPanes {
            session: Some(session.clone()),
            since_revision: Some(first.revision),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(!changed.unchanged);
    assert_eq!(changed.panes.len(), 1);
    assert_ne!(changed.revision, first.revision);
    assert!(changed.panes[0].input_locked);

    client
        .request(Request::Rename {
            target: pane.to_string(),
            session: None,
            kind: Some("pane".into()),
            label: Some("renamed".into()),
        })
        .await
        .unwrap();
    let Response::PaneList(renamed) = client
        .request(Request::ListPanes {
            session: Some(session),
            since_revision: Some(changed.revision),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(!renamed.unchanged);
    assert_eq!(renamed.panes[0].label.as_deref(), Some("renamed"));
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
                b"echo mux-integration-ok\r",
            ),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let Response::Capture(capture) = client
            .request(Request::Capture {
                pane: Some(first.clone()),
                session: Some(session.clone()),
                window: None,
                format: hl_mux::model::CaptureFormat::Text,
                trim: true,
                unwrap: false,
                since_revision: None,
                lines: None,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        let bytes = capture.decode_bytes().unwrap();
        let text = String::from_utf8_lossy(&bytes);
        if text.contains("mux-integration-ok") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "capture did not contain shell output: {text}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let Response::Panes(panes) = client
        .request(Request::ListPanes {
            since_revision: None,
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
                since_revision: None,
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
            since_revision: None,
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
#[cfg_attr(
    windows,
    ignore = "reading another process's working directory is not implemented on Windows"
)]
async fn pane_cwd_tracks_shell_directory_changes() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("cwd".into()),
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
    client
        .request(Request::Input {
            pane: pane.clone(),
            session: Some(session.clone()),
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                b"cd /tmp\n",
            ),
        })
        .await
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::PaneCwd(cwd) = client
            .request(Request::PaneCwd {
                pane: Some(pane.clone()),
                session: Some(session.clone()),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        let expected = std::fs::canonicalize("/tmp")
            .unwrap_or_else(|_| PathBuf::from("/tmp"))
            .display()
            .to_string();
        if cwd.live && cwd.cwd == expected {
            assert_eq!(
                cwd.pid.is_some(),
                cfg!(any(target_os = "linux", target_os = "macos"))
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "pane cwd did not become /tmp: {cwd:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn focus_last_pane_toggles_between_panes() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("last-pane".into()),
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
    let second = split.pane_ids[0].clone();
    for expected in [first, second] {
        client
            .request(Request::Focus {
                session: Some(session.clone()),
                target: "last-pane".into(),
            })
            .await
            .unwrap();
        let Response::Windows(windows) = client
            .request(Request::ListWindows {
                since_revision: None,
                session: Some(session.clone()),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        assert_eq!(windows[0].focused_pane.as_ref(), Some(&expected));
    }
}

#[tokio::test]
async fn indexed_focus_targets_preserve_window_position_ordering() {
    let (_temp, client) = server_client().await;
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
    let first_window = created.window_id.clone();
    let first_pane = created.pane_ids[0].clone();
    let Response::CreatedPane(split) = client
        .request(Request::CreatePane {
            session: Some(session.clone()),
            window: None,
            anchor: None,
            direction: None,
            ratio: 50,
            new_window: true,
            focus: false,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let second_window = split.window_id.clone();

    for target in [
        first_window.short().to_owned(),
        second_window.short().to_owned(),
        first_window
            .suffix()
            .chars()
            .filter(|ch| *ch != '-')
            .take(6)
            .collect::<String>(),
    ] {
        assert_eq!(target.len(), 6);
        client
            .request(Request::Focus {
                session: Some(session.clone()),
                target,
            })
            .await
            .unwrap();
    }

    let overlap = first_pane.short().to_owned();
    client
        .request(Request::Rename {
            target: second_window.to_string(),
            session: Some(session.clone()),
            kind: Some("window".into()),
            label: Some(overlap.clone()),
        })
        .await
        .unwrap();
    client
        .request(Request::Focus {
            session: Some(session.clone()),
            target: overlap,
        })
        .await
        .unwrap();
    let Response::Windows(windows) = client
        .request(Request::ListWindows {
            session: Some(session.clone()),
            since_revision: None,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(windows[0].active);
    assert!(!windows[1].active);
    assert_eq!(windows[0].focused_pane.as_ref(), Some(&first_pane));
}

#[tokio::test]
async fn directional_focus_uses_pane_geometry() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("directional".into()),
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
    let Response::CreatedPane(right) = client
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
    let upper_right = right.pane_ids[0].clone();
    let Response::CreatedPane(below) = client
        .request(Request::CreatePane {
            session: Some(session.clone()),
            window: None,
            anchor: Some(upper_right.to_string()),
            direction: Some(hl_mux::model::SplitDirection::Below),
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
    let lower_right = below.pane_ids[0].clone();
    for (target, expected) in [
        ("up", upper_right.clone()),
        ("down", lower_right.clone()),
        ("left", first.clone()),
    ] {
        client
            .request(Request::Focus {
                session: Some(session.clone()),
                target: format!("direction:{target}"),
            })
            .await
            .unwrap();
        let Response::Windows(windows) = client
            .request(Request::ListWindows {
                since_revision: None,
                session: Some(session.clone()),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        assert_eq!(
            windows[0].focused_pane.as_ref(),
            Some(&expected),
            "{target}"
        );
    }
}

#[tokio::test]
async fn exact_pane_id_outside_session_does_not_shadow_labels() {
    let (_temp, client) = server_client().await;
    let mut spawn = shell_spawn();
    spawn.argv = sleep_argv(5);
    let Response::CreatedSession(first) = client
        .request(Request::NewSession {
            label: Some("first".into()),
            window_label: None,
            spawn: spawn.clone(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let external_id = first.pane_ids[0].to_string();
    spawn.label = Some(external_id.clone());
    let Response::CreatedSession(second) = client
        .request(Request::NewSession {
            label: Some("second".into()),
            window_label: None,
            spawn,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    client
        .request(Request::Input {
            pane: external_id,
            session: Some(second.session_id.to_string()),
            data_base64: String::new(),
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn repeated_node_status_reuses_cached_identity() {
    let (_temp, client) = server_client().await;
    assert!(client.supports_capability(hl_mux::wire::CAPABILITY_STATUS_COMPACT));

    let Response::NodeStatus(first) = client.request(Request::NodeStatus).await.unwrap() else {
        panic!("unexpected first node-status response");
    };
    assert_eq!(first.sessions, 0);
    assert_eq!(first.panes, 0);

    let Response::CreatedSession(_) = client
        .request(Request::NewSession {
            label: Some("status-growth".into()),
            window_label: None,
            spawn: quiet_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected new-session response");
    };
    let Response::NodeStatus(second) = client.request(Request::NodeStatus).await.unwrap() else {
        panic!("unexpected second node-status response");
    };
    assert_eq!(first.node, second.node);
    assert_eq!(first.endpoint, second.endpoint);
    assert_eq!(first.os, second.os);
    assert_eq!(first.arch, second.arch);
    assert_eq!(second.sessions, 1);
    assert_eq!(second.panes, 1);
}

#[tokio::test]
async fn wait_reports_command_exit_status() {
    let (_temp, client) = server_client().await;
    let spawn = SpawnRequest {
        argv: exit_argv(23),
        cwd: None,
        keep_open: false,
        resume: false,
        shell: None,
        shell_none: true,
        interactive: false,
        env: Vec::new(),
        label: Some("waiter".into()),
        scrollback: None,
        rows: None,
        cols: None,
        stream_output: false,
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
#[cfg_attr(windows, ignore = "runs a POSIX shell script")]
async fn many_panes_share_output_lanes_while_one_floods() {
    let (_temp, client) = server_client().await;
    let mut panes = Vec::new();
    for index in 0..24_u32 {
        let script = if index == 0 {
            format!("yes flood | head -c 3000000; echo pool-marker-{index}; exit {index}")
        } else {
            format!("echo pool-marker-{index}; exit {index}")
        };
        let spawn = SpawnRequest {
            argv: vec!["/bin/bash".into(), "-c".into(), script],
            keep_open: true,
            label: Some(format!("pool-{index}")),
            ..shell_spawn()
        };
        let Response::CreatedSession(created) = client
            .request(Request::NewSession {
                label: Some(format!("pool-session-{index}")),
                window_label: None,
                spawn,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        panes.push((index, created));
    }
    for (index, created) in panes {
        let Response::Wait(result) = client
            .request(Request::Wait {
                target: format!("pool-{index}"),
                session: Some(created.session_id.to_string()),
                timeout_ms: Some(30_000),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        assert!(!result.timed_out, "pane {index} never reported its exit");
        assert_eq!(result.exit_status, Some(index as i32));
        let marker = format!("pool-marker-{index}");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let Response::Capture(capture) = client
                .request(Request::Capture {
                    pane: Some(created.pane_ids[0].to_string()),
                    session: Some(created.session_id.to_string()),
                    window: None,
                    format: hl_mux::model::CaptureFormat::Text,
                    trim: true,
                    unwrap: false,
                    since_revision: None,
                    lines: None,
                })
                .await
                .unwrap()
            else {
                panic!("unexpected response");
            };
            let text = String::from_utf8_lossy(&capture.decode_bytes().unwrap()).into_owned();
            if text.contains(&marker) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "pane {index} lost its marker: {text}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

#[tokio::test]
async fn exited_pane_waits_resolve_through_indexed_tombstone_targets() {
    let (_temp, client) = server_client().await;
    let spawn = SpawnRequest {
        argv: exit_argv(23),
        cwd: None,
        keep_open: false,
        resume: false,
        shell: None,
        shell_none: true,
        interactive: false,
        env: Vec::new(),
        label: None,
        scrollback: None,
        rows: None,
        cols: None,
        stream_output: false,
    };
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: None,
            window_label: None,
            spawn,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let pane = created.pane_ids[0].clone();
    let Response::Wait(result) = client
        .request(Request::Wait {
            target: pane.to_string(),
            session: Some(created.session_id.to_string()),
            timeout_ms: Some(5_000),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(result.exit_status, Some(23));

    let prefix = pane
        .suffix()
        .chars()
        .filter(|ch| *ch != '-')
        .take(6)
        .collect::<String>();
    for target in [pane.short().to_owned(), prefix] {
        assert_eq!(target.len(), 6);
        let Response::Wait(result) = client
            .request(Request::Wait {
                target,
                session: None,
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
}

#[tokio::test]
async fn window_waits_resolve_the_lowest_positioned_matching_window() {
    let (_temp, client) = server_client().await;
    let client = std::sync::Arc::new(client);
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
    let first_window = created.window_id.to_string();
    let first_pane = created.pane_ids[0].to_string();
    let Response::CreatedPane(split) = client
        .request(Request::CreatePane {
            session: Some(session.clone()),
            window: None,
            anchor: None,
            direction: None,
            ratio: 50,
            new_window: true,
            focus: false,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let second_window = split.window_id.to_string();

    for window in [second_window.clone(), first_window.clone()] {
        client
            .request(Request::Rename {
                target: window,
                session: Some(session.clone()),
                kind: Some("window".into()),
                label: Some("shared".into()),
            })
            .await
            .unwrap();
    }

    let wait_client = std::sync::Arc::clone(&client);
    let wait_session = session.clone();
    let waiter = tokio::spawn(async move {
        wait_client
            .request(Request::Wait {
                target: "shared".into(),
                session: Some(wait_session),
                timeout_ms: Some(5_000),
            })
            .await
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    client
        .request(Request::ClosePanes {
            targets: vec![first_pane],
            session: Some(session.clone()),
        })
        .await
        .unwrap();
    let Response::Wait(result) = waiter.await.unwrap().unwrap() else {
        panic!("unexpected response");
    };
    assert_eq!(result.kind, "window");
    assert!(!result.timed_out);
    assert_eq!(result.target, first_window);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "runs a POSIX shell script")]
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
                since_revision: None,
                lines: None,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        let bytes = capture.decode_bytes().unwrap();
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
            tailscale_auth: true,
            resize_policy: ResizePolicy::ActiveClient,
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
    let Response::ServerStatus(status) = client.request(Request::ServerStatus).await.unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(
        status
            .capabilities
            .iter()
            .any(|capability| capability == "tailscale_auth")
    );
}

#[tokio::test]
async fn server_status_reports_stable_node_identity_and_tags() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    tokio::spawn(hl_mux::server::run_server_with_node(
        root.clone(),
        100,
        hl_mux::server::ListenOptions::default(),
        hl_mux::server::NodeOptions {
            name: Some("test-mac".into()),
            tags: vec!["macos".into(), "heavy".into()],
        },
    ));
    let deadline = Instant::now() + Duration::from_secs(5);
    let client = loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            break client;
        }
        assert!(Instant::now() < deadline, "server did not start");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let Response::ServerStatus(status) = client.request(Request::ServerStatus).await.unwrap()
    else {
        panic!("unexpected response");
    };
    let node = status.node.expect("node identity missing");
    assert_eq!(node.name, "test-mac");
    assert_eq!(node.os, std::env::consts::OS);
    assert_eq!(node.arch, std::env::consts::ARCH);
    let mut expected_tags = vec![
        std::env::consts::ARCH.to_owned(),
        std::env::consts::OS.to_owned(),
        "heavy".into(),
        "macos".into(),
    ];
    expected_tags.sort();
    expected_tags.dedup();
    assert_eq!(node.tags, expected_tags);
    assert!(
        status
            .capabilities
            .iter()
            .any(|capability| capability == "node_identity")
    );

    let reloaded = hl_mux::server::load_or_create_node(
        &root,
        hl_mux::server::NodeOptions {
            name: None,
            tags: Vec::new(),
        },
    )
    .unwrap();
    assert_eq!(reloaded.id, node.id);
    assert_eq!(reloaded.name, "test-mac");
    assert_eq!(reloaded.tags, expected_tags);
}

#[tokio::test]
async fn conditional_clipboard_polling_skips_unchanged_payloads() {
    let (_temp, client) = server_client().await;
    let Response::ServerStatus(status) = client.request(Request::ServerStatus).await.unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(
        status
            .capabilities
            .iter()
            .any(|capability| capability == "conditional_clipboard")
    );

    let Response::ClipboardPoll(empty) = client
        .request(Request::GetClipboard {
            selection: Some("c".into()),
            since_revision: Some(0),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(!empty.unchanged);
    assert!(empty.contents.is_none());

    let Response::ClipboardPoll(unchanged_empty) = client
        .request(Request::GetClipboard {
            selection: Some("c".into()),
            since_revision: Some(empty.revision),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(unchanged_empty.unchanged);
    assert!(unchanged_empty.contents.is_none());
    assert_eq!(unchanged_empty.revision, empty.revision);

    let bytes = vec![b'x'; 4096];
    client
        .request(Request::SetClipboard {
            selection: "c".into(),
            data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
        })
        .await
        .unwrap();
    let Response::ClipboardPoll(full) = client
        .request(Request::GetClipboard {
            selection: Some("c".into()),
            since_revision: Some(empty.revision),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(!full.unchanged);
    let contents = full.contents.unwrap();
    assert_eq!(contents.byte_len, bytes.len());
    assert_ne!(full.revision, empty.revision);

    let Response::ClipboardPoll(unchanged_full) = client
        .request(Request::GetClipboard {
            selection: Some("c".into()),
            since_revision: Some(full.revision),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(unchanged_full.unchanged);
    assert!(unchanged_full.contents.is_none());
    assert_eq!(unchanged_full.revision, full.revision);

    client.request(Request::ClearClipboard).await.unwrap();
    let Response::ClipboardPoll(cleared) = client
        .request(Request::GetClipboard {
            selection: Some("c".into()),
            since_revision: Some(full.revision),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(!cleared.unchanged);
    assert!(cleared.contents.is_none());
    assert_ne!(cleared.revision, full.revision);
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
            since_revision: None,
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
            .request(Request::GetClipboard {
                since_revision: None,
                selection: None
            })
            .await
            .is_err()
    );
}

#[tokio::test]
#[cfg_attr(windows, ignore = "runs a POSIX shell script")]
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
                since_revision: None,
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

#[tokio::test]
async fn conditional_pane_inspection_skips_unchanged_payloads() {
    let (_temp, client) = server_client().await;
    let created = revision_fixture(&client, None).await;
    let pane = created.pane_ids[0].to_string();
    let session = created.session_id.to_string();
    let Response::PaneInspection(first) = client
        .request(Request::InspectPane {
            target: pane.clone(),
            session: Some(session.clone()),
            since_revision: Some(0),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response")
    };
    assert!(!first.unchanged);
    assert!(first.pane.is_some());
    let Response::PaneInspection(unchanged) = client
        .request(Request::InspectPane {
            target: pane.clone(),
            session: Some(session.clone()),
            since_revision: Some(first.revision),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response")
    };
    assert!(unchanged.unchanged);
    assert!(unchanged.pane.is_none());
    client
        .request(Request::SetPaneInputLock {
            pane: Some(pane.clone()),
            session: Some(session.clone()),
            locked: true,
        })
        .await
        .unwrap();
    let Response::PaneInspection(changed) = client
        .request(Request::InspectPane {
            target: pane,
            session: Some(session),
            since_revision: Some(first.revision),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response")
    };
    assert!(!changed.unchanged);
    assert!(changed.pane.unwrap().input_locked);
    assert_ne!(changed.revision, first.revision);
}

#[tokio::test]
async fn conditional_automation_lists_skip_unchanged_payloads() {
    let (_temp, client) = server_client().await;
    let Response::ServerStatus(status) = client.request(Request::ServerStatus).await.unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(
        status
            .capabilities
            .iter()
            .any(|capability| capability == "conditional_automation_lists")
    );
    let Response::AutomationList(first) = client
        .request(Request::AutomationListConditional { since_revision: 0 })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(!first.unchanged);
    assert!(first.automations.is_empty());
    let Response::AutomationList(unchanged) = client
        .request(Request::AutomationListConditional {
            since_revision: first.revision,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(unchanged.unchanged);
    assert!(unchanged.automations.is_empty());
    assert_eq!(unchanged.revision, first.revision);

    client
        .request(Request::AutomationAdd {
            name: "conditional-automation".into(),
            event: "pane_created".into(),
            session: None,
            once: true,
            command: vec!["/bin/true".into()],
        })
        .await
        .unwrap();
    let Response::AutomationList(changed) = client
        .request(Request::AutomationListConditional {
            since_revision: first.revision,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(!changed.unchanged);
    assert_eq!(changed.automations.len(), 1);
    assert_ne!(changed.revision, first.revision);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "runs a POSIX shell script")]
async fn server_automation_runs_for_matching_events() {
    let (temp, client) = server_client().await;
    let output = temp.path().join("automation.out");
    let script = format!(
        "printf '%s:%s' \"$HL_MUX_EVENT_KIND\" \"$HL_MUX_SESSION\" > '{}'",
        output.display()
    );
    let Response::Automation(automation) = client
        .request(Request::AutomationAdd {
            name: "write-event".into(),
            event: "session_created".into(),
            session: None,
            once: false,
            command: vec!["/bin/sh".into(), "-c".into(), script],
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(automation.name, "write-event");

    client
        .request(Request::NewSession {
            label: Some("automation-target".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(text) = std::fs::read_to_string(&output)
            && text.starts_with("session_created:session:")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "automation did not write its output"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Automations(automations) =
            client.request(Request::AutomationList).await.unwrap()
        else {
            panic!("unexpected response");
        };
        let automation = automations
            .iter()
            .find(|automation| automation.name == "write-event");
        if let Some(automation) = automation
            && automation.runs == 1
            && automation.last_exit_status == Some(0)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "automation stats did not update: {automations:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    client
        .request(Request::AutomationRemove {
            targets: vec!["write-event".into()],
        })
        .await
        .unwrap();
    let Response::Automations(automations) = client.request(Request::AutomationList).await.unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(automations.is_empty());
}

#[tokio::test]
async fn automations_survive_server_restart() {
    let (temp, client) = server_client().await;
    let root = temp.path().to_path_buf();
    client
        .request(Request::AutomationAdd {
            name: "persistent".into(),
            event: "pane_exited".into(),
            session: None,
            once: false,
            command: vec!["/bin/sh".into(), "-c".into(), ":".into()],
        })
        .await
        .unwrap();
    assert!(root.join("automations.json").is_file());
    client.request(Request::ServerStop).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while root.join("server.json").exists() {
        assert!(Instant::now() < deadline, "server did not stop");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    tokio::spawn(run_server(root.clone(), 100));
    let deadline = Instant::now() + Duration::from_secs(5);
    let restarted = loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            break client;
        }
        assert!(Instant::now() < deadline, "server did not restart");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let Response::Automations(automations) =
        restarted.request(Request::AutomationList).await.unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(
        automations
            .iter()
            .any(|automation| automation.name == "persistent"
                && automation.event == "pane_exited"
                && automation.command.ends_with(&[":".into()]))
    );
}

#[tokio::test]
async fn sessions_restore_layout_and_commands_after_server_restart() {
    let (temp, client) = server_client().await;
    let root = temp.path().to_path_buf();
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("restore-me".into()),
            window_label: Some("main".into()),
            spawn: {
                let mut spawn = shell_spawn();
                spawn.resume = true;
                spawn
            },
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let left_id = created.pane_ids[0].clone();
    let mut right_spawn = shell_spawn();
    right_spawn.resume = true;
    right_spawn.label = Some("right".into());
    let Response::CreatedPane(split) = client
        .request(Request::CreatePane {
            session: Some(session.clone()),
            window: None,
            anchor: None,
            direction: Some(hl_mux::model::SplitDirection::Right),
            ratio: 40,
            new_window: false,
            focus: true,
            spawn: right_spawn,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let right_id = split.pane_ids[0].clone();
    client
        .request(Request::SetPaneInputLock {
            pane: Some(right_id.to_string()),
            session: Some(session.clone()),
            locked: true,
        })
        .await
        .unwrap();
    client
        .request(Request::AttachResize {
            session: session.clone(),
            rows: 30,
            cols: 100,
        })
        .await
        .unwrap();

    client.request(Request::ServerStop).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while root.join("server.json").exists() {
        assert!(Instant::now() < deadline, "server did not stop");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        for entry in std::fs::read_dir(root.join("sessions")).unwrap() {
            assert_eq!(
                entry.unwrap().metadata().unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    tokio::spawn(run_server(root.clone(), 100));
    let deadline = Instant::now() + Duration::from_secs(5);
    let restarted = loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            break client;
        }
        assert!(Instant::now() < deadline, "server did not restart");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let Response::Session(inspection) = restarted
        .request(Request::InspectSession {
            since_revision: None,
            target: "restore-me".into(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(inspection.session.id.to_string(), session);
    assert_eq!(inspection.windows.len(), 1);
    assert_eq!(inspection.panes.len(), 2);
    assert_eq!(inspection.windows[0].label.as_deref(), Some("main"));
    assert_eq!(inspection.windows[0].focused_pane.as_ref(), Some(&right_id));
    let left = inspection
        .panes
        .iter()
        .find(|pane| pane.id == left_id)
        .expect("left pane missing");
    let right = inspection
        .panes
        .iter()
        .find(|pane| pane.id == right_id)
        .expect("right pane missing");
    assert_eq!(right.label.as_deref(), Some("right"));
    assert!(right.input_locked);
    assert_eq!(left.rows, 30);
    assert_eq!(right.rows, 30);
    assert!(right.cols < left.cols);
    assert_eq!(right.command, shell_spawn().argv);

    restarted
        .request(Request::Input {
            pane: left_id.short().to_owned(),
            session: Some(session.clone()),
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                b"echo restored-command-alive\r",
            ),
        })
        .await
        .unwrap();
    capture_contains(
        &restarted,
        &session,
        &left_id.to_string(),
        "restored-command-alive",
    )
    .await;

    restarted.request(Request::ServerStop).await.unwrap();
}

#[tokio::test]
async fn restore_keeps_active_window_when_earlier_windows_are_pruned() {
    let (temp, client) = server_client().await;
    let root = temp.path().to_path_buf();
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("active-window-restore".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let mut resumable = shell_spawn();
    resumable.resume = true;
    let Response::CreatedPane(second) = client
        .request(Request::CreatePane {
            session: Some(session.clone()),
            window: None,
            anchor: None,
            direction: None,
            ratio: 50,
            new_window: true,
            focus: true,
            spawn: resumable,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };

    client.request(Request::ServerStop).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while root.join("server.json").exists() {
        assert!(Instant::now() < deadline, "server did not stop");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    tokio::spawn(run_server(root.clone(), 100));
    let deadline = Instant::now() + Duration::from_secs(5);
    let restarted = loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            break client;
        }
        assert!(Instant::now() < deadline, "server did not restart");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let Response::Session(inspection) = restarted
        .request(Request::InspectSession {
            since_revision: None,
            target: "active-window-restore".into(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(inspection.windows.len(), 1);
    assert_eq!(inspection.windows[0].id, second.window_id);
    assert_eq!(inspection.active_window, Some(second.window_id));
}

#[tokio::test]
async fn non_resumable_panes_do_not_restart_after_server_restart() {
    let (temp, client) = server_client().await;
    let root = temp.path().to_path_buf();
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("not-resumed".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(created.pane_ids.len(), 1);

    client.request(Request::ServerStop).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while root.join("server.json").exists() {
        assert!(Instant::now() < deadline, "server did not stop");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    tokio::spawn(run_server(root.clone(), 100));
    let deadline = Instant::now() + Duration::from_secs(5);
    let restarted = loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            break client;
        }
        assert!(Instant::now() < deadline, "server did not restart");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let Response::Sessions(sessions) = restarted.request(Request::ListSessions).await.unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(sessions.is_empty());
}

#[tokio::test]
async fn removed_sessions_do_not_restore_after_server_restart() {
    let (temp, client) = server_client().await;
    let root = temp.path().to_path_buf();
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("removed".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    client
        .request(Request::KillSessions {
            targets: vec![created.session_id.to_string()],
        })
        .await
        .unwrap();
    client.request(Request::ServerStop).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while root.join("server.json").exists() {
        assert!(Instant::now() < deadline, "server did not stop");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    tokio::spawn(run_server(root.clone(), 100));
    let deadline = Instant::now() + Duration::from_secs(5);
    let restarted = loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            break client;
        }
        assert!(Instant::now() < deadline, "server did not restart");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let Response::Sessions(sessions) = restarted.request(Request::ListSessions).await.unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(sessions.is_empty());
    restarted.request(Request::ServerStop).await.unwrap();
}

async fn capture_contains(client: &MuxClient, session: &str, pane: &str, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Capture(capture) = client
            .request(Request::Capture {
                pane: Some(pane.to_owned()),
                session: Some(session.to_owned()),
                window: None,
                format: hl_mux::model::CaptureFormat::Text,
                trim: true,
                unwrap: false,
                since_revision: None,
                lines: None,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        let bytes = capture.decode_bytes().unwrap();
        let text = String::from_utf8_lossy(&bytes);
        if text.contains(needle) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "capture did not contain {needle}: {text}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn broadcast_inputs_to_running_panes_across_sessions() {
    let (temp, client) = server_client().await;
    let root = temp.path().to_path_buf();
    let mut targets = Vec::new();
    for index in 0..2 {
        let Response::CreatedSession(created) = client
            .request(Request::NewSession {
                label: Some(format!("broadcast-{index}")),
                window_label: None,
                spawn: shell_spawn(),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        targets.push((
            created.session_id.to_string(),
            created.pane_ids[0].to_string(),
        ));
    }

    hl_mux::cli::run_mux(
        root,
        hl_mux::cli::MuxCommand::Broadcast {
            text: Some("echo broadcast-integration-ok".into()),
            session: None,
            all: true,
            no_enter: false,
        },
        Default::default(),
    )
    .await
    .unwrap();

    for (session, pane) in targets {
        capture_contains(&client, &session, &pane, "broadcast-integration-ok").await;
    }
}

#[tokio::test]
async fn capture_honors_window_targets() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("windows".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let first = created.pane_ids[0].to_string();
    client
        .request(Request::Input {
            pane: first.clone(),
            session: Some(session.clone()),
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                b"echo first-window-marker\r",
            ),
        })
        .await
        .unwrap();
    client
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
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Capture(capture) = client
            .request(Request::Capture {
                pane: None,
                session: Some(session.clone()),
                window: Some("1".into()),
                format: hl_mux::model::CaptureFormat::Text,
                trim: true,
                unwrap: false,
                since_revision: None,
                lines: None,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        let bytes = capture.decode_bytes().unwrap();
        let text = String::from_utf8_lossy(&bytes);
        if text.contains("first-window-marker") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "window capture missed output: {text}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        client
            .request(Request::Capture {
                pane: Some(first),
                session: Some(session),
                window: Some("2".into()),
                format: hl_mux::model::CaptureFormat::Text,
                trim: true,
                unwrap: false,
                since_revision: None,
                lines: None,
            })
            .await
            .is_err()
    );
}

#[tokio::test]
async fn indexed_pane_targets_resolve_and_follow_renames() {
    let (_temp, client) = server_client().await;
    let spawn = SpawnRequest {
        label: Some("lblsix".into()),
        ..shell_spawn()
    };
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: None,
            window_label: None,
            spawn,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let pane = created.pane_ids[0].clone();
    let prefix = pane
        .suffix()
        .chars()
        .filter(|ch| *ch != '-')
        .take(6)
        .collect::<String>();
    for target in [pane.short().to_owned(), prefix, "lblsix".into()] {
        let Response::Pane(inspected) = client
            .request(Request::InspectPane {
                since_revision: None,
                target,
                session: Some(session.clone()),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        assert_eq!(inspected.id, pane);
    }

    let suffix = pane.short().to_owned();
    client
        .request(Request::Rename {
            target: pane.to_string(),
            session: Some(session.clone()),
            kind: Some("pane".into()),
            label: Some(suffix.clone()),
        })
        .await
        .unwrap();
    client
        .request(Request::Rename {
            target: pane.to_string(),
            session: Some(session.clone()),
            kind: Some("pane".into()),
            label: Some("newlbl".into()),
        })
        .await
        .unwrap();
    let Response::Pane(by_suffix) = client
        .request(Request::InspectPane {
            since_revision: None,
            target: suffix,
            session: Some(session.clone()),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(by_suffix.id, pane);
    assert!(
        client
            .request(Request::InspectPane {
                since_revision: None,
                target: "lblsix".into(),
                session: Some(session.clone()),
            })
            .await
            .is_err()
    );
    let Response::Pane(inspected) = client
        .request(Request::InspectPane {
            since_revision: None,
            target: "newlbl".into(),
            session: Some(session),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(inspected.id, pane);
}

#[tokio::test]
async fn indexed_session_targets_resolve_and_follow_renames() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("sesses".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.clone();
    let prefix = session
        .suffix()
        .chars()
        .filter(|ch| *ch != '-')
        .take(6)
        .collect::<String>();
    for target in [session.short().to_owned(), prefix, "sesses".into()] {
        let Response::Session(inspected) = client
            .request(Request::InspectSession {
                since_revision: None,
                target,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        assert_eq!(inspected.session.id, session);
    }

    let suffix = session.short().to_owned();
    client
        .request(Request::Rename {
            target: session.to_string(),
            session: None,
            kind: Some("session".into()),
            label: Some(suffix.clone()),
        })
        .await
        .unwrap();
    client
        .request(Request::Rename {
            target: session.to_string(),
            session: None,
            kind: Some("session".into()),
            label: Some("newses".into()),
        })
        .await
        .unwrap();
    let Response::Session(by_suffix) = client
        .request(Request::InspectSession {
            since_revision: None,
            target: suffix,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(by_suffix.session.id, session);
    assert!(
        client
            .request(Request::InspectSession {
                since_revision: None,
                target: "sesses".into(),
            })
            .await
            .is_err()
    );
    let Response::Session(inspected) = client
        .request(Request::InspectSession {
            since_revision: None,
            target: "newses".into(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(inspected.session.id, session);
}

#[tokio::test]
async fn indexed_rename_resolution_matches_and_preserves_ambiguity() {
    let (_temp, client) = server_client().await;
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
    let pane = created.pane_ids[0].clone();

    for target in [pane.short().to_owned(), {
        pane.suffix()
            .chars()
            .filter(|ch| *ch != '-')
            .take(6)
            .collect::<String>()
    }] {
        assert_eq!(target.len(), 6);
        client
            .request(Request::Rename {
                target,
                session: Some(session.clone()),
                kind: Some("pane".into()),
                label: Some("worker".into()),
            })
            .await
            .unwrap();
    }
    client
        .request(Request::Rename {
            target: "worker".into(),
            session: Some(session.clone()),
            kind: None,
            label: Some("unique".into()),
        })
        .await
        .unwrap();

    client
        .request(Request::Rename {
            target: created.window_id.to_string(),
            session: Some(session.clone()),
            kind: Some("window".into()),
            label: Some("shared".into()),
        })
        .await
        .unwrap();
    client
        .request(Request::Rename {
            target: pane.to_string(),
            session: Some(session.clone()),
            kind: Some("pane".into()),
            label: Some("shared".into()),
        })
        .await
        .unwrap();
    assert!(
        client
            .request(Request::Rename {
                target: "shared".into(),
                session: Some(session.clone()),
                kind: None,
                label: Some("other".into()),
            })
            .await
            .is_err()
    );
    client
        .request(Request::Rename {
            target: "shared".into(),
            session: Some(session),
            kind: Some("window".into()),
            label: Some("window".into()),
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn indexed_window_targets_resolve_and_follow_renames() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: None,
            window_label: Some("winsix".into()),
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let window = created.window_id.clone();
    let prefix = window
        .suffix()
        .chars()
        .filter(|ch| *ch != '-')
        .take(6)
        .collect::<String>();
    for target in [window.short().to_owned(), prefix, "winsix".into()] {
        client
            .request(Request::SetWindowLayout {
                target: Some(target),
                session: Some(session.clone()),
                layout: hl_mux::model::WindowLayoutPreset::Rows,
                main_ratio: 60,
            })
            .await
            .unwrap();
    }

    let suffix = window.short().to_owned();
    for label in [suffix.clone(), "newwin".into()] {
        client
            .request(Request::Rename {
                target: window.to_string(),
                session: Some(session.clone()),
                kind: Some("window".into()),
                label: Some(label),
            })
            .await
            .unwrap();
    }
    client
        .request(Request::SetWindowLayout {
            target: Some(suffix),
            session: Some(session.clone()),
            layout: hl_mux::model::WindowLayoutPreset::Rows,
            main_ratio: 60,
        })
        .await
        .unwrap();
    assert!(
        client
            .request(Request::SetWindowLayout {
                target: Some("winsix".into()),
                session: Some(session.clone()),
                layout: hl_mux::model::WindowLayoutPreset::Rows,
                main_ratio: 60,
            })
            .await
            .is_err()
    );
    client
        .request(Request::SetWindowLayout {
            target: Some("newwin".into()),
            session: Some(session),
            layout: hl_mux::model::WindowLayoutPreset::Rows,
            main_ratio: 60,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn rename_updates_session_window_and_pane_labels() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("before".into()),
            window_label: Some("window-before".into()),
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let pane = created.pane_ids[0].to_string();

    for (target, kind, label) in [
        ("before", Some("session"), Some("after")),
        ("window-before", Some("window"), Some("window-after")),
        (pane.as_str(), None, Some("worker")),
    ] {
        let Response::Renamed(renamed) = client
            .request(Request::Rename {
                target: target.into(),
                session: Some(session.clone()),
                kind: kind.map(str::to_owned),
                label: label.map(str::to_owned),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        assert_eq!(renamed.label.as_deref(), label);
    }

    let Response::Sessions(sessions) = client.request(Request::ListSessions).await.unwrap() else {
        panic!("unexpected response");
    };
    assert_eq!(sessions[0].label.as_deref(), Some("after"));
    let Response::Windows(windows) = client
        .request(Request::ListWindows {
            since_revision: None,
            session: Some(session.clone()),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(windows[0].label.as_deref(), Some("window-after"));
    let Response::Panes(panes) = client
        .request(Request::ListPanes {
            since_revision: None,
            session: Some(session.clone()),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(panes[0].label.as_deref(), Some("worker"));

    let Response::Renamed(renamed) = client
        .request(Request::Rename {
            target: "worker".into(),
            session: Some(session),
            kind: Some("pane".into()),
            label: None,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(renamed.label, None);
}

#[tokio::test]
async fn swap_panes_exchanges_layout_positions() {
    let (_temp, client) = server_client().await;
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
    let Response::CreatedPane(split) = client
        .request(Request::CreatePane {
            session: Some(session.clone()),
            window: None,
            anchor: None,
            direction: Some(hl_mux::model::SplitDirection::Right),
            ratio: 25,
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
    async fn pane_cols(client: &MuxClient, pane: &str) -> u16 {
        let Response::Pane(info) = client
            .request(Request::InspectPane {
                since_revision: None,
                target: pane.into(),
                session: None,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        info.cols
    }
    let first_before = pane_cols(&client, &first).await;
    let second_before = pane_cols(&client, &second).await;
    assert_ne!(first_before, second_before);
    client
        .request(Request::SwapPanes {
            first: first.clone(),
            second: second.clone(),
        })
        .await
        .unwrap();
    assert_eq!(pane_cols(&client, &first).await, second_before);
    assert_eq!(pane_cols(&client, &second).await, first_before);
}

#[tokio::test]
async fn live_panes_move_across_sessions_without_restarting() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(source) = client
        .request(Request::NewSession {
            label: Some("move-source".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let Response::CreatedSession(target) = client
        .request(Request::NewSession {
            label: Some("move-target".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    client
        .request(Request::CreatePane {
            session: Some(source.session_id.to_string()),
            window: None,
            anchor: None,
            direction: Some(hl_mux::model::SplitDirection::Right),
            ratio: 50,
            new_window: false,
            focus: true,
            spawn: shell_spawn(),
        })
        .await
        .unwrap();
    let moved = source.pane_ids[0].to_string();
    let Response::CreatedPane(moved_response) = client
        .request(Request::MovePane {
            pane: moved.clone(),
            session: Some(target.session_id.to_string()),
            window: None,
            direction: Some(hl_mux::model::SplitDirection::Below),
            ratio: 40,
            new_window: false,
            focus: true,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(moved_response.session_id, target.session_id);
    assert_eq!(moved_response.pane_ids, source.pane_ids);

    let Response::Panes(source_panes) = client
        .request(Request::ListPanes {
            since_revision: None,
            session: Some(source.session_id.to_string()),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let Response::Panes(target_panes) = client
        .request(Request::ListPanes {
            since_revision: None,
            session: Some(target.session_id.to_string()),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(source_panes.len(), 1);
    assert_eq!(target_panes.len(), 2);
    let moved_info = target_panes
        .iter()
        .find(|pane| pane.id == source.pane_ids[0])
        .expect("moved pane is not in the target session");
    assert_eq!(moved_info.session, target.session_id);
    assert_eq!(moved_info.window, Some(moved_response.window_id.clone()));

    client
        .request(Request::Input {
            pane: moved,
            session: Some(target.session_id.to_string()),
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                b"echo mux-move-still-live\r",
            ),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let Response::Capture(capture) = client
            .request(Request::Capture {
                pane: Some(source.pane_ids[0].to_string()),
                session: Some(target.session_id.to_string()),
                window: None,
                format: hl_mux::model::CaptureFormat::Text,
                trim: true,
                unwrap: false,
                since_revision: None,
                lines: None,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        let bytes = capture.decode_bytes().unwrap();
        let text = String::from_utf8_lossy(&bytes);
        if text.contains("mux-move-still-live") {
            break;
        }
        assert!(Instant::now() < deadline, "moved pane did not stay live");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn even_layout_preset_rearranges_and_resizes_panes() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("layout".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let first = created.pane_ids[0].to_string();
    let Response::CreatedPane(second) = client
        .request(Request::CreatePane {
            session: Some(session.clone()),
            window: None,
            anchor: Some(first.clone()),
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
    let second = second.pane_ids[0].to_string();
    client
        .request(Request::CreatePane {
            session: Some(session.clone()),
            window: None,
            anchor: Some(second),
            direction: Some(hl_mux::model::SplitDirection::Below),
            ratio: 50,
            new_window: false,
            focus: true,
            spawn: shell_spawn(),
        })
        .await
        .unwrap();
    client
        .request(Request::AttachResize {
            session: session.clone(),
            rows: 30,
            cols: 90,
        })
        .await
        .unwrap();
    client
        .request(Request::ApplyLayout {
            session: Some(session.clone()),
            window: None,
            preset: hl_mux::model::LayoutPreset::EvenColumns,
        })
        .await
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let Response::Panes(panes) = client
            .request(Request::ListPanes {
                since_revision: None,
                session: Some(session.clone()),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        if panes.len() == 3
            && panes.iter().all(|pane| pane.rows == 30)
            && panes
                .iter()
                .map(|pane| pane.cols)
                .max()
                .unwrap()
                .saturating_sub(panes.iter().map(|pane| pane.cols).min().unwrap())
                <= 1
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "panes did not even out: {panes:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn window_layout_presets_resize_live_panes() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("layouts".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let window = created.window_id.to_string();
    for _ in 0..2 {
        client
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
            .unwrap();
    }
    client
        .request(Request::SetWindowLayout {
            target: Some(window.clone()),
            session: Some(session.clone()),
            layout: hl_mux::model::WindowLayoutPreset::Rows,
            main_ratio: 60,
        })
        .await
        .unwrap();
    let Response::Panes(panes) = client
        .request(Request::ListPanes {
            since_revision: None,
            session: Some(session.clone()),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(panes.len(), 3);
    assert!(panes.iter().all(|pane| pane.cols == 80));
    assert!(panes.iter().all(|pane| (1..=8).contains(&pane.rows)));

    client
        .request(Request::SetWindowLayout {
            target: Some(window),
            session: Some(session.clone()),
            layout: hl_mux::model::WindowLayoutPreset::MainLeft,
            main_ratio: 60,
        })
        .await
        .unwrap();
    let Response::Panes(panes) = client
        .request(Request::ListPanes {
            since_revision: None,
            session: Some(session.clone()),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let focused = panes
        .iter()
        .max_by_key(|pane| pane.cols)
        .expect("missing panes");
    assert!(focused.cols >= 45);
    assert!(panes.iter().any(|pane| pane.cols < focused.cols));
}

#[tokio::test]
async fn windows_reorder_without_losing_active_window() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("reorder".into()),
            window_label: Some("one".into()),
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    for label in ["two", "three"] {
        client
            .request(Request::CreatePane {
                session: Some(session.clone()),
                window: None,
                anchor: None,
                direction: None,
                ratio: 50,
                new_window: true,
                focus: true,
                spawn: SpawnRequest {
                    label: Some(label.into()),
                    ..shell_spawn()
                },
            })
            .await
            .unwrap();
    }
    let Response::Session(before) = client
        .request(Request::InspectSession {
            since_revision: None,
            target: session.clone(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(before.windows.len(), 3);
    let third = before.windows[2].id.to_string();
    client
        .request(Request::MoveWindow {
            target: third.clone(),
            session: Some(session.clone()),
            position: 1,
        })
        .await
        .unwrap();
    let Response::Session(after) = client
        .request(Request::InspectSession {
            since_revision: None,
            target: session.clone(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(after.windows[0].id.to_string(), third);
    assert_eq!(after.windows[1].id, before.windows[0].id);
    assert_eq!(after.windows[2].id, before.windows[1].id);
    assert_eq!(after.active_window.as_ref(), Some(&after.windows[0].id));
    assert!(after.windows[0].active);
}

#[tokio::test]
async fn server_status_reports_memory_usage() {
    let (_temp, client) = server_client().await;
    #[cfg(not(target_os = "linux"))]
    {
        let Response::ServerStatus(status) = client.request(Request::ServerStatus).await.unwrap()
        else {
            panic!("unexpected response");
        };
        assert!(status.pid > 0);
    }
    #[cfg(target_os = "linux")]
    {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let Response::ServerStatus(status) =
                client.request(Request::ServerStatus).await.unwrap()
            else {
                panic!("unexpected response");
            };
            assert!(status.pid > 0);
            if status.memory_bytes.is_some_and(|bytes| bytes > 0) {
                break;
            }
            assert!(Instant::now() < deadline, "memory usage did not populate");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

#[tokio::test]
async fn node_status_counts_only_running_panes_as_active() {
    let (_temp, client) = server_client().await;
    let Response::NodeStatus(initial) = client.request(Request::NodeStatus).await.unwrap() else {
        panic!("unexpected response");
    };
    assert_eq!(initial.active_panes, Some(0));

    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: None,
            window_label: None,
            spawn: quiet_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let Response::NodeStatus(running) = client.request(Request::NodeStatus).await.unwrap() else {
        panic!("unexpected response");
    };
    assert_eq!(running.panes, 1);
    assert_eq!(running.active_panes, Some(1));

    client
        .request(Request::ClosePanes {
            targets: vec![created.pane_ids[0].to_string()],
            session: Some(created.session_id.to_string()),
        })
        .await
        .unwrap();
    let Response::NodeStatus(closed) = client.request(Request::NodeStatus).await.unwrap() else {
        panic!("unexpected response");
    };
    assert_eq!(closed.panes, 0);
    assert_eq!(closed.active_panes, Some(0));
}

#[tokio::test]
async fn node_status_active_count_drops_after_natural_pane_exit() {
    let (_temp, client) = server_client().await;
    let mut spawn = quiet_spawn();
    spawn.argv = exit_argv(7);
    let Response::CreatedSession(_) = client
        .request(Request::NewSession {
            label: None,
            window_label: None,
            spawn,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::NodeStatus(status) = client.request(Request::NodeStatus).await.unwrap()
        else {
            panic!("unexpected response");
        };
        if status.active_panes == Some(0) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "pane exit did not update active count"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn server_status_counts_only_running_panes_as_active() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(_) = client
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
    let Response::ServerStatus(status) = client.request(Request::ServerStatus).await.unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(status.panes, 1);
    assert_eq!(status.active_panes, Some(1));
}

#[tokio::test]
async fn pane_input_lock_rejects_input_until_unlocked() {
    let (_temp, client) = server_client().await;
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
    let pane = created.pane_ids[0].to_string();
    client
        .request(Request::SetPaneInputLock {
            pane: Some(pane.clone()),
            session: None,
            locked: true,
        })
        .await
        .unwrap();
    let encoded = base64::engine::general_purpose::STANDARD.encode(b"echo locked\n");
    let error = client
        .request(Request::Input {
            pane: pane.clone(),
            session: None,
            data_base64: encoded.clone(),
        })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("input is locked"));
    client
        .request(Request::SetPaneInputLock {
            pane: Some(pane.clone()),
            session: None,
            locked: false,
        })
        .await
        .unwrap();
    client
        .request(Request::Input {
            pane,
            session: None,
            data_base64: encoded,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn event_subscriptions_filter_event_kinds() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("event-filter".into()),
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
    let mut events = client.events();
    client
        .request(Request::SubscribeEvents {
            session: Some(session.clone()),
            pane: None,
            window: None,
            all: false,
            kinds: vec!["pane_exit*".into()],
            since_seq: None,
        })
        .await
        .unwrap();
    client
        .request(Request::ClosePanes {
            targets: vec![split.pane_ids[0].to_string()],
            session: Some(session.clone()),
        })
        .await
        .unwrap();
    let exiting = SpawnRequest {
        argv: exit_argv(19),
        label: Some("filtered-exit".into()),
        ..shell_spawn()
    };
    let Response::CreatedPane(exiting_created) = client
        .request(Request::CreatePane {
            session: Some(session.clone()),
            window: None,
            anchor: None,
            direction: Some(hl_mux::model::SplitDirection::Below),
            ratio: 50,
            new_window: false,
            focus: true,
            spawn: exiting,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "missing filtered exit event");
        let Ok(Ok(event)) = tokio::time::timeout(Duration::from_millis(250), events.recv()).await
        else {
            continue;
        };
        assert_ne!(event.kind, "pane_closed");
        if event.kind == "pane_exited" && event.pane.as_ref() == exiting_created.pane_ids.first() {
            assert_eq!(
                event
                    .data
                    .get("exit_status")
                    .and_then(|value| value.as_i64()),
                Some(19)
            );
            break;
        }
    }
}

#[tokio::test]
async fn zoomed_pane_resizes_to_full_window() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("zoom".into()),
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
    let zoom_target = split.pane_ids[0].to_string();
    client
        .request(Request::Zoom {
            session: Some(session.clone()),
            pane: Some(zoom_target.clone()),
            on: Some(true),
        })
        .await
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    let (zoomed_cols, zoomed_rows) = loop {
        let Response::Panes(panes) = client
            .request(Request::ListPanes {
                since_revision: None,
                session: Some(session.clone()),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        let zoomed = panes
            .iter()
            .find(|pane| pane.id.to_string() == zoom_target)
            .unwrap();
        if zoomed.cols == 80 && zoomed.rows == 24 {
            break (zoomed.cols, zoomed.rows);
        }
        assert!(
            Instant::now() < deadline,
            "zoomed pane did not resize: {}x{}",
            zoomed.cols,
            zoomed.rows
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!((zoomed_cols, zoomed_rows), (80, 24));

    client
        .request(Request::Zoom {
            session: Some(session.clone()),
            pane: Some(zoom_target.clone()),
            on: Some(false),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let Response::Panes(panes) = client
            .request(Request::ListPanes {
                since_revision: None,
                session: Some(session.clone()),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        let zoomed = panes
            .iter()
            .find(|pane| pane.id.to_string() == zoom_target)
            .unwrap();
        if zoomed.cols < 80 {
            break;
        }
        assert!(Instant::now() < deadline, "pane size was not restored");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn event_subscription_rejects_unknown_sessions() {
    let (_temp, client) = server_client().await;
    assert!(
        client
            .request(Request::SubscribeEvents {
                session: Some("missing".into()),
                pane: None,
                window: None,
                all: false,
                kinds: Vec::new(),
                since_seq: None,
            })
            .await
            .is_err()
    );
}

#[tokio::test]
async fn pane_exit_events_include_window_and_status() {
    let (_temp, client) = server_client().await;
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
    let pane = created.pane_ids[0].to_string();
    client
        .request(Request::SubscribeEvents {
            session: Some(session.clone()),
            pane: None,
            window: None,
            all: false,
            kinds: Vec::new(),
            since_seq: None,
        })
        .await
        .unwrap();
    let mut events = client.events();
    client
        .request(Request::Input {
            pane,
            session: Some(session),
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                b"exit 7\r",
            ),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let event = tokio::time::timeout(Duration::from_millis(200), events.recv()).await;
        if let Ok(Ok(event)) = event
            && event.kind == "pane_exited"
            && event.data["exit_status"] == serde_json::json!(7)
        {
            assert_eq!(event.window, Some(created.window_id.clone()));
            break;
        }
        assert!(Instant::now() < deadline, "pane exit event was not emitted");
    }
}

#[tokio::test]
async fn window_event_filters_resolve_positions_and_include_pane_events() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("filtered-window-events".into()),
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
    client
        .request(Request::SubscribeEvents {
            session: Some(session.clone()),
            pane: None,
            window: Some("1".into()),
            all: false,
            kinds: vec!["pane_input_locked".into()],
            since_seq: None,
        })
        .await
        .unwrap();
    let mut events = client.events();
    client
        .request(Request::SetPaneInputLock {
            pane: Some(pane.to_string()),
            session: Some(session),
            locked: true,
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(Ok(event)) = tokio::time::timeout(Duration::from_millis(200), events.recv()).await
            && event.kind == "pane_input_locked"
            && event.pane.as_ref() == Some(&pane)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "missing filtered pane lock event"
        );
    }
}

#[tokio::test]
async fn event_subscriptions_filter_panes_on_the_server() {
    let (_temp, client) = server_client().await;
    let mut first_spawn = shell_spawn();
    first_spawn.label = Some("first".into());
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("filtered-pane-events".into()),
            window_label: None,
            spawn: first_spawn,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let first = created.pane_ids[0].clone();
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
    let second = split.pane_ids[0].clone();
    client
        .request(Request::SubscribeEvents {
            session: Some(session.clone()),
            pane: Some("first".into()),
            window: None,
            all: false,
            kinds: vec!["pane_exited".into()],
            since_seq: None,
        })
        .await
        .unwrap();
    let mut events = client.events();
    for pane in [&first, &second] {
        client.input(pane, b"exit 11\r").await.unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut matched = false;
    while Instant::now() < deadline && !matched {
        if let Ok(Ok(event)) = tokio::time::timeout(Duration::from_millis(200), events.recv()).await
            && event.kind == "pane_exited"
        {
            assert_eq!(event.pane.as_ref(), Some(&first));
            matched = true;
        }
    }
    assert!(matched, "missing filtered pane exit event");
    let quiet = tokio::time::sleep(Duration::from_millis(300));
    tokio::pin!(quiet);
    loop {
        tokio::select! {
            _ = &mut quiet => break,
            event = events.recv() => {
                if let Ok(event) = event
                    && event.kind == "pane_exited"
                {
                    assert_eq!(event.pane.as_ref(), Some(&first));
                }
            }
        }
    }
}

#[tokio::test]
async fn keep_open_pane_exit_does_not_finish_window_wait() {
    let (_temp, client) = server_client().await;
    let mut spawn = shell_spawn();
    spawn.keep_open = true;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: None,
            window_label: None,
            spawn,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let window = created.window_id.to_string();
    let pane = created.pane_ids[0].to_string();
    client
        .request(Request::Input {
            pane,
            session: Some(session.clone()),
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                b"exit 7\r",
            ),
        })
        .await
        .unwrap();
    let Response::Wait(wait) = client
        .request(Request::Wait {
            target: window,
            session: Some(session),
            timeout_ms: Some(300),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(wait.timed_out);
}

#[tokio::test]
async fn closing_last_pane_emits_window_closed() {
    let (_temp, client) = server_client().await;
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
    client
        .request(Request::SubscribeEvents {
            session: Some(session.clone()),
            pane: None,
            window: None,
            all: false,
            kinds: Vec::new(),
            since_seq: None,
        })
        .await
        .unwrap();
    let mut events = client.events();
    client
        .request(Request::CloseWindow {
            target: created.window_id.to_string(),
            session: Some(session),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let event = tokio::time::timeout(Duration::from_millis(200), events.recv()).await;
        if let Ok(Ok(event)) = event
            && event.kind == "window_closed"
        {
            assert_eq!(event.window, Some(created.window_id.clone()));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "window close event was not emitted"
        );
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "runs a POSIX shell script")]
async fn session_and_window_waits_preserve_final_exit_status() {
    let (_temp, client) = server_client().await;
    let client = std::sync::Arc::new(client);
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
    let window = created.window_id.to_string();
    let pane = created.pane_ids[0].to_string();

    let wait_client = std::sync::Arc::clone(&client);
    let wait_window = window.clone();
    let wait_session = session.clone();
    let window_task = tokio::spawn(async move {
        wait_client
            .request(Request::Wait {
                target: wait_window,
                session: Some(wait_session),
                timeout_ms: Some(5_000),
            })
            .await
    });
    let wait_client = std::sync::Arc::clone(&client);
    let wait_session = session.clone();
    let session_task = tokio::spawn(async move {
        wait_client
            .request(Request::Wait {
                target: wait_session,
                session: None,
                timeout_ms: Some(5_000),
            })
            .await
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    client
        .request(Request::Input {
            pane,
            session: Some(session),
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                b"sleep 0.2; exit 0\n",
            ),
        })
        .await
        .unwrap();

    let Response::Wait(window_wait) = window_task.await.unwrap().unwrap() else {
        panic!("unexpected response");
    };
    assert_eq!(window_wait.exit_status, Some(0));
    let Response::Wait(session_wait) = session_task.await.unwrap().unwrap() else {
        panic!("unexpected response");
    };
    assert_eq!(session_wait.exit_status, Some(0));
}

#[tokio::test]
async fn closed_window_and_session_retain_exit_status_for_late_waits() {
    let (_temp, client) = server_client().await;
    let spawn = SpawnRequest {
        keep_open: true,
        ..shell_spawn()
    };
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("seslab".into()),
            window_label: Some("winlab".into()),
            spawn,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let window = created.window_id.to_string();
    let pane = created.pane_ids[0].to_string();
    client
        .request(Request::Input {
            pane: pane.clone(),
            session: Some(session.clone()),
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                b"exit 23\r",
            ),
        })
        .await
        .unwrap();
    let Response::Wait(pane_wait) = client
        .request(Request::Wait {
            target: pane.clone(),
            session: Some(session.clone()),
            timeout_ms: Some(5_000),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(pane_wait.exit_status, Some(23));
    client
        .request(Request::ClosePanes {
            targets: vec![pane],
            session: Some(session.clone()),
        })
        .await
        .unwrap();

    for target in [window, session, "winlab".to_owned(), "seslab".to_owned()] {
        let Response::Wait(wait) = client
            .request(Request::Wait {
                target,
                session: None,
                timeout_ms: Some(5_000),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        assert_eq!(wait.exit_status, Some(23));
        assert!(!wait.timed_out);
    }
}

#[tokio::test]
async fn closed_pane_label_retains_exit_status_for_late_waits() {
    let (_temp, client) = server_client().await;
    let spawn = SpawnRequest {
        keep_open: true,
        label: Some("waiter".into()),
        ..shell_spawn()
    };
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: None,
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
        .request(Request::Input {
            pane: pane.clone(),
            session: Some(session.clone()),
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                b"exit 23\r",
            ),
        })
        .await
        .unwrap();
    let Response::Wait(pane_wait) = client
        .request(Request::Wait {
            target: pane.clone(),
            session: Some(session.clone()),
            timeout_ms: Some(5_000),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(pane_wait.exit_status, Some(23));
    client
        .request(Request::ClosePanes {
            targets: vec![pane],
            session: Some(session),
        })
        .await
        .unwrap();

    let Response::Wait(label_wait) = client
        .request(Request::Wait {
            target: "waiter".into(),
            session: None,
            timeout_ms: Some(5_000),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(label_wait.exit_status, Some(23));
    assert!(!label_wait.timed_out);
}

#[tokio::test]
async fn live_wait_labels_shadow_closed_tombstones() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(closed) = client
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
    let closed_window = closed.window_id.to_string();
    client
        .request(Request::ClosePanes {
            targets: vec![closed.pane_ids[0].to_string()],
            session: Some(closed.session_id.to_string()),
        })
        .await
        .unwrap();

    let Response::CreatedSession(live) = client
        .request(Request::NewSession {
            label: Some(closed_window.clone()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let Response::Wait(wait) = client
        .request(Request::Wait {
            target: closed_window,
            session: None,
            timeout_ms: Some(100),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(wait.timed_out);
    client
        .request(Request::KillSessions {
            targets: vec![live.session_id.to_string()],
        })
        .await
        .unwrap();
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[tokio::test]
#[cfg_attr(windows, ignore = "runs a python3 terminal script")]
async fn terminal_palette_queries_receive_replies() {
    let (temp, client) = server_client().await;
    let script = temp.path().join("query_palette.py");
    std::fs::write(
        &script,
        r#"import os, select, sys, termios, tty
old = termios.tcgetattr(0)
try:
    tty.setraw(0)
    os.write(1, b'\x1b]4;1;?\x1b\\')
    data = b''
    while not data.endswith(b'\x1b\\') and len(data) < 128:
        ready, _, _ = select.select([0], [], [], 2)
        if not ready:
            break
        data += os.read(0, 128)
finally:
    termios.tcsetattr(0, termios.TCSADRAIN, old)
os.write(1, data.hex().encode())
"#,
    )
    .unwrap();
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("palette-it".into()),
            window_label: None,
            spawn: SpawnRequest {
                argv: vec!["python3".into(), script.display().to_string()],
                cwd: None,
                keep_open: true,
                resume: false,
                shell: None,
                shell_none: true,
                interactive: false,
                env: Vec::new(),
                label: None,
                scrollback: None,
                rows: None,
                cols: None,
                stream_output: false,
            },
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let pane = created.pane_ids[0].to_string();
    let session = created.session_id.to_string();
    let expected = hex_encode(b"\x1b]4;1;rgb:8080/0000/0000\x1b\\");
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
                since_revision: None,
                lines: None,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        let bytes = capture.decode_bytes().unwrap();
        let text = String::from_utf8_lossy(&bytes);
        if text.contains(&expected) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "capture did not contain palette reply hex {expected}: {text}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "runs a POSIX shell script")]
async fn osc_program_status_drives_structured_pane_activity() {
    let (_temp, client) = server_client().await;
    let mut spawn = shell_spawn();
    spawn.keep_open = true;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("program-status".into()),
            window_label: None,
            spawn,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let pane = created.pane_ids[0].clone();
    let session = created.session_id.to_string();
    let inspect = async |client: &MuxClient| {
        let Response::Pane(pane) = client
            .request(Request::InspectPane {
                since_revision: None,
                target: pane.to_string(),
                session: Some(session.clone()),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        pane
    };

    client.input(&pane, b"printf '\\033]7501;state=blocked:kind=permission:progress=42:app=terraform:msg=QXBwbHk/\\033\\\\'\n").await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let info = loop {
        let info = inspect(&client).await;
        if info.activity == hl_mux::model::PaneActivity::WaitingForApproval {
            break info;
        }
        assert!(
            Instant::now() < deadline,
            "pane did not become blocked: {info:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let record = info
        .program_records
        .iter()
        .find(|record| record.id.is_empty())
        .unwrap();
    assert_eq!(record.progress, Some(42));
    assert_eq!(record.app.as_deref(), Some("terraform"));
    assert_eq!(record.message.as_deref(), Some("Apply?"));

    client
        .input(
            &pane,
            b"printf '\\033]7501;state=working:progress=50\\033\\\\'\n",
        )
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let info = inspect(&client).await;
        if info.activity == hl_mux::model::PaneActivity::Working {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "pane did not become working: {info:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    client
        .input(&pane, b"printf '\\033]133;A\\033\\\\'\n")
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let info = inspect(&client).await;
        if info.program_records.is_empty() && info.activity == hl_mux::model::PaneActivity::Running
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "working record survived shell prompt: {info:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    client
        .input(
            &pane,
            b"printf '\\033]7501;state=done:msg=RG9uZQ==\\033\\\\'; exit\n",
        )
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let info = inspect(&client).await;
        if matches!(info.status, hl_mux::model::PaneStatus::Exited(_))
            && info.activity == hl_mux::model::PaneActivity::Done
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "done record did not survive exit: {info:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "runs a POSIX shell script")]
async fn pane_activity_events_report_structured_transitions() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("activity-events".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let pane = created.pane_ids[0].clone();
    let mut events = client.events();
    client
        .request(Request::SubscribeEvents {
            session: Some(created.session_id.to_string()),
            pane: None,
            window: None,
            all: false,
            kinds: vec!["pane_activity_changed".into()],
            since_seq: None,
        })
        .await
        .unwrap();

    let wait_for_activity =
        async |events: &mut tokio::sync::broadcast::Receiver<hl_mux::model::Event>,
               activity: &str| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match tokio::time::timeout(Duration::from_millis(100), events.recv()).await {
                    Ok(Ok(event))
                        if event.kind == "pane_activity_changed"
                            && event.pane.as_ref() == Some(&pane)
                            && event.data.get("activity").and_then(|value| value.as_str())
                                == Some(activity) =>
                    {
                        break event;
                    }
                    _ => assert!(
                        Instant::now() < deadline,
                        "missing pane_activity_changed for {activity}"
                    ),
                }
            }
        };

    client
        .input(
            &pane,
            b"printf \'\\033]7501;state=working:app=cargo\\033\\\\\'\n",
        )
        .await
        .unwrap();
    let event = wait_for_activity(&mut events, "working").await;
    assert_eq!(
        event.data.get("previous").and_then(|value| value.as_str()),
        Some("running")
    );

    client
        .input(&pane, b"printf \'\\033]133;A\\033\\\\\'\n")
        .await
        .unwrap();
    let event = wait_for_activity(&mut events, "running").await;
    assert_eq!(
        event.data.get("previous").and_then(|value| value.as_str()),
        Some("working")
    );
}

#[tokio::test]
#[cfg_attr(windows, ignore = "runs a POSIX shell script")]
async fn batched_pane_activity_reports_structured_status_for_a_session() {
    let (_temp, client) = server_client().await;
    let Response::ServerStatus(server_status) =
        client.request(Request::ServerStatus).await.unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(
        server_status
            .capabilities
            .iter()
            .any(|capability| capability == "pane_status_fanin")
    );
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("batched-status".into()),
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
    let first = created.pane_ids[0].clone();
    client
        .input(
            &first,
            b"printf '\\033]7501;state=blocked:kind=permission:msg=QXBwbHk/\\033\\\\'\n",
        )
        .await
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::PaneActivities(activities) = client
            .request(Request::ListPaneActivities {
                session: Some(session.clone()),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        if activities.len() == 2
            && activities.iter().any(|pane| {
                pane.id == first
                    && pane.activity == hl_mux::model::PaneActivity::WaitingForApproval
                    && pane.program_records.iter().any(|record| {
                        record.kind == Some(hl_mux::model::ProgramBlockedKind::Permission)
                    })
            })
        {
            assert!(activities.iter().any(|pane| pane.id == split.pane_ids[0]));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "batched activities did not include blocked pane: {activities:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn pane_idle_events_resume_after_output_quiets() {
    let (_temp, client) = server_client_with_idle_timeout(Duration::from_millis(120)).await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("idle-events".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let pane = created.pane_ids[0].clone();
    let mut events = client.events();
    client
        .request(Request::SubscribeEvents {
            session: Some(created.session_id.to_string()),
            pane: None,
            window: None,
            all: false,
            kinds: vec!["pane_idle".into(), "pane_activity_changed".into()],
            since_seq: None,
        })
        .await
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut saw_legacy_idle = false;
    let mut saw_activity_idle = false;
    while !saw_legacy_idle || !saw_activity_idle {
        match tokio::time::timeout(Duration::from_millis(100), events.recv()).await {
            Ok(Ok(event)) if event.kind == "pane_idle" && event.pane.as_ref() == Some(&pane) => {
                saw_legacy_idle = true;
            }
            Ok(Ok(event))
                if event.kind == "pane_activity_changed"
                    && event.pane.as_ref() == Some(&pane)
                    && event.data.get("activity").and_then(|value| value.as_str())
                        == Some("idle") =>
            {
                saw_activity_idle = true;
            }
            _ => assert!(
                Instant::now() < deadline,
                "missing initial idle events: legacy={saw_legacy_idle} activity={saw_activity_idle}"
            ),
        }
    }

    client.input(&pane, b"echo idle-reset\r").await.unwrap();
    let restarted = Instant::now();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match tokio::time::timeout(Duration::from_millis(100), events.recv()).await {
            Ok(Ok(event))
                if event.kind == "pane_activity_changed"
                    && event.pane.as_ref() == Some(&pane)
                    && event.data.get("activity").and_then(|value| value.as_str())
                        == Some("running") =>
            {
                break;
            }
            _ => assert!(
                Instant::now() < deadline,
                "missing running activity after output"
            ),
        }
    }

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut saw_legacy_idle = false;
    let mut saw_activity_idle = false;
    while !saw_legacy_idle || !saw_activity_idle {
        match tokio::time::timeout(Duration::from_millis(100), events.recv()).await {
            Ok(Ok(event)) if event.kind == "pane_idle" && event.pane.as_ref() == Some(&pane) => {
                saw_legacy_idle = true;
            }
            Ok(Ok(event))
                if event.kind == "pane_activity_changed"
                    && event.pane.as_ref() == Some(&pane)
                    && event.data.get("activity").and_then(|value| value.as_str())
                        == Some("idle") =>
            {
                saw_activity_idle = true;
            }
            _ => assert!(
                Instant::now() < deadline,
                "missing post-output idle events: legacy={saw_legacy_idle} activity={saw_activity_idle}"
            ),
        }
    }
    assert!(
        restarted.elapsed() >= Duration::from_millis(80),
        "pane_idle repeated before output quieted: {:?}",
        restarted.elapsed()
    );
}

#[tokio::test]
async fn detaching_active_attachment_restores_previous_attach_size() {
    let (temp, first) = server_client().await;
    let Response::CreatedSession(created) = first
        .request(Request::NewSession {
            label: Some("attach-size-restore".into()),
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

    let Response::Attach(_) = first
        .request(Request::Attach {
            session: session.clone(),
            rows: 20,
            cols: 100,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let second = MuxClient::connect_root(temp.path(), false).await.unwrap();
    let Response::Attach(_) = second
        .request(Request::Attach {
            session: session.clone(),
            rows: 10,
            cols: 40,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };

    let pane_size = async |client: &MuxClient| {
        let Response::Pane(inspected) = client
            .request(Request::InspectPane {
                since_revision: None,
                target: pane.to_string(),
                session: Some(session.clone()),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        (inspected.rows, inspected.cols)
    };
    assert_eq!(pane_size(&first).await, (10, 40));

    first
        .request(Request::AttachResize {
            session: session.clone(),
            rows: 18,
            cols: 90,
        })
        .await
        .unwrap();
    assert_eq!(pane_size(&first).await, (10, 40));

    second.detach().await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if pane_size(&first).await == (18, 90) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "detaching the active client did not restore the previous attach size"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    first.detach().await.unwrap();
}

#[tokio::test]
async fn compressed_attach_snapshots_decode() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("compressed-attach".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let pane = created.pane_ids[0].clone();
    tokio::time::sleep(Duration::from_millis(150)).await;
    client
        .input(&pane, b"echo compressed-snapshot-ok\r")
        .await
        .unwrap();
    let mut snapshots = client.snapshots();
    let Response::Attach(_) = client
        .request(Request::Attach {
            session: created.session_id.to_string(),
            rows: 24,
            cols: 80,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(snapshot) = snapshots.borrow().clone() {
            let found = snapshot.panes.iter().any(|pane| {
                pane.rows
                    .iter()
                    .any(|row| String::from_utf8_lossy(row).contains("compressed-snapshot-ok"))
            });
            if found {
                break;
            }
        }
        if tokio::time::timeout(Duration::from_millis(500), snapshots.changed())
            .await
            .is_err()
        {
            assert!(Instant::now() < deadline, "snapshot missing shell output");
        }
    }
    client.detach().await.unwrap();
}

#[tokio::test]
async fn delta_attach_snapshots_track_new_output() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("delta-attach".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let Response::Attach(_) = client
        .request(Request::Attach {
            session: created.session_id.to_string(),
            rows: 25,
            cols: 81,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };

    let mut snapshots = client.snapshots();
    tokio::time::timeout(Duration::from_secs(2), snapshots.changed())
        .await
        .unwrap()
        .unwrap();
    let pane = created.pane_ids[0].clone();
    client
        .input(&pane, b"echo delta-snapshot-ok\r")
        .await
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        tokio::time::timeout_at(deadline.into(), snapshots.changed())
            .await
            .unwrap()
            .unwrap();
        let snapshot = snapshots.borrow().clone().unwrap();
        let found = snapshot.panes.iter().any(|pane| {
            pane.rows
                .iter()
                .any(|row| String::from_utf8_lossy(row).contains("delta-snapshot-ok"))
        });
        if found {
            break;
        }
        assert!(Instant::now() < deadline, "snapshot missing shell output");
    }
    client.detach().await.unwrap();
}

#[tokio::test]
#[cfg_attr(windows, ignore = "runs a python3 terminal script")]
async fn compressed_capture_decodes_large_repetitive_output() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("compressed-capture".into()),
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
        .input(&pane, b"python3 -c 'print(\"x\"*8000)'\n")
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
                since_revision: None,
                lines: None,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        let bytes = capture.decode_bytes().unwrap();
        let text = String::from_utf8_lossy(&bytes);
        if text.matches('x').count() > 7_000 {
            assert_eq!(capture.encoding.as_deref(), Some("zstd"));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "capture missing repetitive output: {text}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn conditional_capture_returns_empty_payload_until_revision_changes() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("conditional-capture".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let pane = created.pane_ids[0].clone();
    let session = created.session_id.to_string();
    let capture = async |since_revision: Option<String>| {
        let Response::Capture(capture) = client
            .request(Request::Capture {
                pane: Some(pane.to_string()),
                session: Some(session.clone()),
                window: None,
                format: hl_mux::model::CaptureFormat::Text,
                trim: true,
                unwrap: false,
                since_revision,
                lines: None,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        capture
    };

    client
        .input(&pane, b"echo conditional-first\r")
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let initial = loop {
        let capture = capture(None).await;
        let text = String::from_utf8_lossy(&capture.decode_bytes().unwrap()).into_owned();
        if text.contains("conditional-first") {
            break capture;
        }
        assert!(Instant::now() < deadline, "missing initial output: {text}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    let settled = capture(None).await;
    assert!(!initial.revision.is_empty());

    let unchanged = capture(Some(settled.revision.clone())).await;
    assert!(unchanged.unchanged);
    assert_eq!(unchanged.revision, settled.revision);
    assert!(unchanged.bytes_base64.is_empty());

    let Response::Capture(different_format) = client
        .request(Request::Capture {
            pane: Some(pane.to_string()),
            session: Some(session.clone()),
            window: None,
            format: hl_mux::model::CaptureFormat::Vt,
            trim: true,
            unwrap: false,
            since_revision: Some(settled.revision.clone()),
            lines: None,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(!different_format.unchanged);

    let Response::CreatedPane(_) = client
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
    let Response::Capture(focus_changed) = client
        .request(Request::Capture {
            pane: None,
            session: Some(session.clone()),
            window: None,
            format: hl_mux::model::CaptureFormat::Text,
            trim: true,
            unwrap: false,
            since_revision: Some(settled.revision.clone()),
            lines: None,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_ne!(focus_changed.pane, pane);
    assert!(!focus_changed.unchanged);

    client
        .input(&pane, b"echo conditional-second\r")
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let changed = loop {
        let capture = capture(Some(settled.revision.clone())).await;
        if !capture.unchanged {
            let text = String::from_utf8_lossy(&capture.decode_bytes().unwrap()).into_owned();
            if text.contains("conditional-second") {
                break capture;
            }
        }
        assert!(
            Instant::now() < deadline,
            "missing changed capture: {capture:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_ne!(changed.revision, settled.revision);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "runs a POSIX shell script")]
async fn capture_lines_returns_only_the_tail() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("capture-tail".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    client
        .input(
            &created.pane_ids[0],
            b"for i in $(seq 1 200); do echo row-$i; done\n",
        )
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Capture(capture) = client
            .request(Request::Capture {
                pane: Some(created.pane_ids[0].to_string()),
                session: Some(created.session_id.to_string()),
                window: None,
                format: hl_mux::model::CaptureFormat::Text,
                trim: true,
                unwrap: false,
                since_revision: None,
                lines: Some(20),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        let bytes = capture.decode_bytes().unwrap();
        let text = String::from_utf8_lossy(&bytes);
        if text.contains("row-200") {
            assert!(text.contains("row-190"), "missing tail row: {text}");
            assert!(!text.contains("row-180"), "kept pre-tail row: {text}");
            break;
        }
        assert!(Instant::now() < deadline, "missing tail output: {text}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn local_mux_socket_is_owner_only_and_serves_clients() {
    let (_temp, client) = server_client().await;
    let socket = _temp.path().join("control.sock");
    assert!(socket.exists(), "local control socket was not created");
    use std::os::unix::fs::PermissionsExt as _;
    assert_eq!(
        socket.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(matches!(
        client.request(Request::Ping).await.unwrap(),
        Response::Pong
    ));
}

#[tokio::test]
async fn stream_pane_exactly_resumes_missed_output_after_reconnect() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("stream-exact-resume".into()),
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
    let first_stream = MuxClient::connect_root(_temp.path(), false).await.unwrap();
    let Response::Capture(initial) = first_stream
        .request(Request::StreamPane {
            pane: pane.clone(),
            session: Some(session.clone()),
            rows: Some(24),
            cols: Some(80),
            compressed: true,
            since_output_offset: None,
            after: None,
            require_unwatched: false,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected initial stream response");
    };
    assert!(!initial.resumed);
    let position = initial.output_offset.unwrap();
    drop(first_stream);

    client
        .input(
            &created.pane_ids[0],
            b"printf exact-resume-marker; exec sleep 60\n",
        )
        .await
        .unwrap();
    capture_contains(&client, &session, &pane, "exact-resume-marker").await;

    let resumed_stream = MuxClient::connect_root(_temp.path(), false).await.unwrap();
    let Response::Capture(replay) = resumed_stream
        .request(Request::StreamPane {
            pane: pane.clone(),
            session: Some(session.clone()),
            rows: Some(24),
            cols: Some(80),
            compressed: true,
            since_output_offset: None,
            after: Some(position),
            require_unwatched: false,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected resume response");
    };
    assert!(replay.resumed, "reconnect did not exact-resume");
    assert!(replay.available_from.unwrap() <= position);
    let end = replay.output_offset.unwrap();
    let replay_bytes = replay.decode_bytes().unwrap();
    assert_eq!(end - position, replay_bytes.len() as u64);
    assert!(
        String::from_utf8_lossy(&replay_bytes).contains("exact-resume-marker"),
        "exact replay missed output: {}",
        String::from_utf8_lossy(&replay_bytes)
    );

    let Response::Capture(exhausted) = resumed_stream
        .request(Request::StreamPane {
            pane: pane.clone(),
            session: Some(session.clone()),
            rows: Some(24),
            cols: Some(80),
            compressed: true,
            since_output_offset: None,
            after: Some(end),
            require_unwatched: false,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected exhausted replay response");
    };
    assert!(exhausted.resumed);
    assert_eq!(exhausted.output_offset, Some(end));
    assert!(exhausted.decode_bytes().unwrap().is_empty());
}

#[tokio::test]
#[cfg_attr(windows, ignore = "runs a python3 terminal script")]
async fn stream_pane_falls_back_to_baseline_when_replay_is_evicted() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("stream-resume-evicted".into()),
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
    let first_stream = MuxClient::connect_root(_temp.path(), false).await.unwrap();
    let Response::Capture(initial) = first_stream
        .request(Request::StreamPane {
            pane: pane.clone(),
            session: Some(session.clone()),
            rows: Some(24),
            cols: Some(80),
            compressed: true,
            since_output_offset: None,
            after: None,
            require_unwatched: false,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected initial stream response");
    };
    let position = initial.output_offset.unwrap();
    drop(first_stream);

    client
        .input(
            &created.pane_ids[0],
            b"python3 -c \"print('x'*90000);print('resume'+'-evicted-end')\"\n",
        )
        .await
        .unwrap();
    capture_contains(&client, &session, &pane, "resume-evicted-end").await;

    let resumed_stream = MuxClient::connect_root(_temp.path(), false).await.unwrap();
    let Response::Capture(fallback) = resumed_stream
        .request(Request::StreamPane {
            pane,
            session: Some(session),
            rows: Some(24),
            cols: Some(80),
            compressed: true,
            since_output_offset: None,
            after: Some(position),
            require_unwatched: false,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected fallback response");
    };
    assert!(
        !fallback.resumed,
        "evicted replay incorrectly exact-resumed"
    );
    assert!(fallback.available_from.unwrap() > position);
    let baseline = fallback.decode_bytes().unwrap();
    assert!(
        String::from_utf8_lossy(&baseline).contains("resume-evicted-end"),
        "fallback baseline missing final output"
    );
}

#[tokio::test]
async fn event_subscription_replays_journal_after_sequence() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("journal-replay".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let mut events = client.events();
    client
        .request(Request::SubscribeEvents {
            session: Some(session),
            pane: None,
            window: None,
            all: false,
            kinds: vec!["pane_created".into()],
            since_seq: Some(0),
        })
        .await
        .unwrap();

    let mut replayed_sequence = None;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "missing journal replay");
        let event = tokio::time::timeout(Duration::from_millis(250), events.recv())
            .await
            .unwrap()
            .unwrap();
        if event.kind == "pane_created" {
            assert_eq!(event.pane, Some(created.pane_ids[0].clone()));
            assert!(event.sequence > 0);
            replayed_sequence = Some(event.sequence);
        } else if event.kind == "sync_caught_up" {
            assert_eq!(event.data["replayed"], serde_json::json!(1));
            assert_eq!(event.data["reset"], serde_json::json!(false));
            break;
        }
    }

    let Response::CreatedPane(split) = client
        .request(Request::CreatePane {
            session: Some(created.session_id.to_string()),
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
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "missing live event after replay");
        let event = tokio::time::timeout(Duration::from_millis(250), events.recv())
            .await
            .unwrap()
            .unwrap();
        if event.kind == "pane_created" && event.pane.as_ref() == split.pane_ids.first() {
            assert!(event.sequence > replayed_sequence.unwrap());
            break;
        }
        if event.kind == "pane_created" {
            assert_ne!(event.sequence, replayed_sequence.unwrap());
        }
    }
}

#[tokio::test]
async fn event_subscription_uses_cursor_for_delta_replay() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("journal-cursor".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let Response::ServerStatus(status) = client.request(Request::ServerStatus).await.unwrap()
    else {
        panic!("unexpected response");
    };
    let cursor = status.event_journal.unwrap().latest_sequence;
    client
        .request(Request::Rename {
            target: session.clone(),
            session: None,
            kind: Some("session".into()),
            label: Some("renamed-after-cursor".into()),
        })
        .await
        .unwrap();

    let mut events = client.events();
    client
        .request(Request::SubscribeEvents {
            session: Some(session),
            pane: None,
            window: None,
            all: false,
            kinds: vec!["session_created".into(), "session_renamed".into()],
            since_seq: Some(cursor),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut renamed_sequence = None;
    loop {
        assert!(Instant::now() < deadline, "missing cursor replay");
        let event = tokio::time::timeout(Duration::from_millis(250), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert_ne!(event.kind, "session_created");
        if event.kind == "session_renamed" {
            assert!(event.sequence > cursor);
            renamed_sequence = Some(event.sequence);
        } else if event.kind == "sync_caught_up" {
            assert_eq!(event.data["replayed"], serde_json::json!(1));
            assert_eq!(event.data["oldest_sequence"], serde_json::json!(1));
            assert!(renamed_sequence.is_some());
            break;
        }
    }
}

#[tokio::test]
async fn event_subscription_replay_preserves_compressed_batch_order() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("journal-compressed-replay".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    for index in 0..300 {
        client
            .request(Request::Rename {
                target: session.clone(),
                session: None,
                kind: Some("session".into()),
                label: Some(format!("compressed-replay-{index:02}")),
            })
            .await
            .unwrap();
    }

    let mut events = client.events();
    let collector = tokio::spawn(async move {
        let mut labels = Vec::new();
        let mut previous_sequence = 0;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(Instant::now() < deadline, "missing compressed replay");
            let event = tokio::time::timeout(Duration::from_millis(250), events.recv())
                .await
                .unwrap()
                .unwrap();
            if event.kind == "session_renamed" {
                assert!(event.sequence > previous_sequence);
                previous_sequence = event.sequence;
                labels.push(event.data["label"].as_str().unwrap().to_owned());
            } else if event.kind == "sync_caught_up" {
                assert_eq!(event.data["replayed"], serde_json::json!(300));
                return labels;
            }
        }
    });
    client
        .request(Request::SubscribeEvents {
            session: Some(session),
            pane: None,
            window: None,
            all: false,
            kinds: vec!["session_renamed".into()],
            since_seq: Some(0),
        })
        .await
        .unwrap();
    let labels = collector.await.unwrap();
    assert_eq!(labels.len(), 300);
    assert_eq!(labels[0], "compressed-replay-00");
    assert_eq!(labels[299], "compressed-replay-299");
}

#[tokio::test]
async fn event_journal_survives_server_restart() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    let server = tokio::spawn(run_server(root.clone(), 100));
    let deadline = Instant::now() + Duration::from_secs(5);
    let client = loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            break client;
        }
        assert!(Instant::now() < deadline, "server did not start");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("journal-restart".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let Response::ServerStatus(status) = client.request(Request::ServerStatus).await.unwrap()
    else {
        panic!("unexpected response");
    };
    let latest_before_restart = status.event_journal.unwrap().latest_sequence;
    client.request(Request::ServerStop).await.unwrap();
    drop(client);
    let deadline = Instant::now() + Duration::from_secs(5);
    while hl_mux::server::read_server_file(&root).is_some() {
        assert!(Instant::now() < deadline, "server did not stop");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    server.abort();

    tokio::spawn(run_server(root.clone(), 100));
    let deadline = Instant::now() + Duration::from_secs(5);
    let client = loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            break client;
        }
        assert!(Instant::now() < deadline, "server did not restart");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let Response::ServerStatus(status) = client.request(Request::ServerStatus).await.unwrap()
    else {
        panic!("unexpected response");
    };
    let journal = status.event_journal.unwrap();
    assert!(journal.durable);
    assert!(journal.latest_sequence >= latest_before_restart);
    assert!(journal.retained_events > 0);

    let mut events = client.events();
    client
        .request(Request::SubscribeEvents {
            session: None,
            pane: None,
            window: None,
            all: true,
            kinds: vec!["session_created".into()],
            since_seq: Some(0),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "missing replay after restart");
        let event = tokio::time::timeout(Duration::from_millis(250), events.recv())
            .await
            .unwrap()
            .unwrap();
        if event.kind == "session_created" {
            assert_eq!(event.session, Some(created.session_id.clone()));
            assert!(event.sequence <= latest_before_restart);
            break;
        }
    }
}

#[tokio::test]
async fn configured_event_journal_capacity_survives_restart() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    let options = hl_mux::journal::EventJournalOptions {
        capacity_events: 2,
        capacity_bytes: hl_mux::journal::EVENT_JOURNAL_MEMORY_BYTES,
    };
    let server = tokio::spawn(run_server_with_idle_timeout_and_event_journal(
        root.clone(),
        100,
        ListenOptions::default(),
        Duration::from_secs(30),
        options,
    ));
    let deadline = Instant::now() + Duration::from_secs(5);
    let client = loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            break client;
        }
        assert!(Instant::now() < deadline, "server did not start");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    client
        .request(Request::NewSession {
            label: Some("journal-configured".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap();
    let Response::ServerStatus(status) = client.request(Request::ServerStatus).await.unwrap()
    else {
        panic!("unexpected response");
    };
    let journal = status.event_journal.unwrap();
    assert_eq!(journal.capacity_events, 2);
    assert!(journal.retained_events <= 2);
    let latest_before_restart = journal.latest_sequence;
    client.request(Request::ServerStop).await.unwrap();
    drop(client);
    let deadline = Instant::now() + Duration::from_secs(5);
    while hl_mux::server::read_server_file(&root).is_some() {
        assert!(Instant::now() < deadline, "server did not stop");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    server.abort();

    tokio::spawn(run_server_with_idle_timeout_and_event_journal(
        root.clone(),
        100,
        ListenOptions::default(),
        Duration::from_secs(30),
        options,
    ));
    let deadline = Instant::now() + Duration::from_secs(5);
    let client = loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            break client;
        }
        assert!(Instant::now() < deadline, "server did not restart");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let Response::ServerStatus(status) = client.request(Request::ServerStatus).await.unwrap()
    else {
        panic!("unexpected response");
    };
    let journal = status.event_journal.unwrap();
    assert_eq!(journal.capacity_events, 2);
    assert!(journal.retained_events <= 2);
    assert!(journal.latest_sequence >= latest_before_restart);

    let mut events = client.events();
    client
        .request(Request::SubscribeEvents {
            session: None,
            pane: None,
            window: None,
            all: true,
            kinds: Vec::new(),
            since_seq: Some(0),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "missing configured journal sync");
        let event = tokio::time::timeout(Duration::from_millis(250), events.recv())
            .await
            .unwrap()
            .unwrap();
        if event.kind == "sync_reset" {
            assert_eq!(event.data["requested_after_seq"], serde_json::json!(0));
            break;
        }
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "runs a POSIX shell script")]
async fn streamed_output_arrives_as_ordered_binary_frames() {
    let (_temp, client) = server_client().await;
    let mut outputs = client.outputs();
    let mut spawn = shell_spawn();
    spawn.argv = vec![
        "/bin/bash".into(),
        "-c".into(),
        "printf stream-one; sleep 0.05; for i in $(seq 1 500); do printf x; done; printf stream-two".into(),
    ];
    spawn.stream_output = true;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("stream-output".into()),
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
    let mut streamed = Vec::new();
    let mut next_offset = 0u64;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "stream did not finish");
        let chunk = tokio::time::timeout(Duration::from_secs(1), outputs.recv())
            .await
            .unwrap()
            .unwrap();
        if chunk.pane != pane {
            continue;
        }
        assert!(
            chunk.wire_bytes <= chunk.len() + 21,
            "sequenced output used the verbose pane-id frame: wire={} len={}",
            chunk.wire_bytes,
            chunk.len()
        );
        let offset = chunk.offset.expect("sequenced output chunk");
        if chunk.is_empty() {
            while offset > next_offset {
                next_offset =
                    catchup_stream_output(&client, &session, &pane, next_offset, &mut streamed)
                        .await;
            }
            assert_eq!(offset, next_offset, "EOF offset skipped output");
            break;
        }
        let bytes = chunk.bytes().unwrap();
        if offset > next_offset {
            next_offset =
                catchup_stream_output(&client, &session, &pane, next_offset, &mut streamed).await;
        }
        append_stream_overlap(&mut streamed, &mut next_offset, offset, &bytes);
    }
    let text = String::from_utf8_lossy(&streamed);
    let one = text.find("stream-one").unwrap();
    let two = text
        .find("stream-two")
        .unwrap_or_else(|| panic!("missing stream-two in {text:?}"));
    assert!(one < two, "stream output was out of order: {text:?}");
}

#[tokio::test]
#[cfg_attr(windows, ignore = "runs a python3 terminal script")]
async fn stream_pane_since_output_offset_returns_incremental_bytes() {
    let (_temp, client) = server_client().await;
    let mut outputs = client.outputs();
    let mut spawn = shell_spawn();
    spawn.argv = vec![
        "python3".into(),
        "-c".into(),
        "import sys,termios;fd=sys.stdin.fileno();attrs=termios.tcgetattr(fd);attrs[3]&=~termios.ECHO;termios.tcsetattr(fd,termios.TCSANOW,attrs);sys.stdin.read(2);sys.stdout.write('INCREMENTAL_FIRST\\n');sys.stdout.flush();sys.stdin.read(2);sys.stdout.write('INCREMENTAL_SECOND\\n');sys.stdout.flush();sys.stdin.read(2);sys.stdout.write('INCREMENTAL_THIRD\\n');sys.stdout.flush()".into(),
    ];
    spawn.keep_open = true;
    spawn.stream_output = true;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("incremental-stream".into()),
            window_label: None,
            spawn,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let pane_id = created.pane_ids[0].clone();
    let pane = pane_id.to_string();
    client.input(&pane_id, b"a\n").await.unwrap();
    let mut expected_offset = 0u64;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "missing first streamed output");
        let chunk = tokio::time::timeout(Duration::from_secs(1), outputs.recv())
            .await
            .unwrap()
            .unwrap();
        if chunk.pane != pane || chunk.is_empty() {
            continue;
        }
        assert_eq!(chunk.offset, Some(expected_offset));
        expected_offset += chunk.len() as u64;
        if chunk
            .bytes()
            .is_some_and(|bytes| String::from_utf8_lossy(&bytes).contains("INCREMENTAL_FIRST"))
        {
            break;
        }
    }
    client.input(&pane_id, b"b\n").await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Capture(capture) = client
            .request(Request::Capture {
                pane: Some(pane.clone()),
                session: Some(created.session_id.to_string()),
                window: None,
                format: hl_mux::model::CaptureFormat::Text,
                trim: true,
                unwrap: false,
                since_revision: None,
                lines: None,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        if String::from_utf8_lossy(&capture.decode_bytes().unwrap()).contains("INCREMENTAL_SECOND")
        {
            break;
        }
        assert!(Instant::now() < deadline, "missing second output");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let Response::Capture(catchup) = client
        .request(Request::StreamPane {
            pane: pane.clone(),
            session: Some(created.session_id.to_string()),
            compressed: true,
            since_output_offset: Some(expected_offset),
            after: None,
            require_unwatched: false,
            rows: None,
            cols: None,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(catchup.output_delta, "catchup was not incremental");
    let bytes = catchup.decode_bytes().unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("INCREMENTAL_SECOND"), "{text}");
    assert!(!text.contains("INCREMENTAL_FIRST"), "{text}");
    assert_eq!(
        bytes.len() as u64,
        catchup.output_offset.unwrap() - expected_offset
    );

    let pre_resize_offset = catchup.output_offset.unwrap();
    client
        .request(Request::ResizePane {
            pane: pane.clone(),
            session: Some(created.session_id.to_string()),
            rows: 30,
            cols: 100,
        })
        .await
        .unwrap();
    client.input(&pane_id, b"c\n").await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Capture(capture) = client
            .request(Request::Capture {
                pane: Some(pane.clone()),
                session: Some(created.session_id.to_string()),
                window: None,
                format: hl_mux::model::CaptureFormat::Text,
                trim: true,
                unwrap: false,
                since_revision: None,
                lines: None,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        if String::from_utf8_lossy(&capture.decode_bytes().unwrap()).contains("INCREMENTAL_THIRD") {
            break;
        }
        assert!(Instant::now() < deadline, "missing post-resize output");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let Response::Capture(after_resize) = client
        .request(Request::StreamPane {
            pane: pane.clone(),
            session: Some(created.session_id.to_string()),
            compressed: true,
            since_output_offset: Some(pre_resize_offset - 1),
            after: None,
            require_unwatched: false,
            rows: None,
            cols: None,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(
        !after_resize.output_delta,
        "catch-up crossed a terminal resize"
    );
    assert!(
        after_resize.scrollback_complete,
        "a full stream baseline should advertise complete scrollback replay"
    );
}

#[tokio::test]
#[cfg_attr(windows, ignore = "runs a python3 terminal script")]
async fn stream_pane_large_incremental_catchup_falls_back_when_full_capture_is_smaller() {
    let (_temp, client) = server_client().await;
    let mut spawn = shell_spawn();
    spawn.argv = vec![
        "python3".into(),
        "-c".into(),
        "import sys,random;r=random.Random(17);chars=[chr(33+i) for i in range(94)];[(sys.stdout.write(''.join(chars[r.randrange(94)] for _ in range(79))+'\\n')) for _ in range(1024)];sys.stdout.write('INCOMPRESSIBLE_DONE\\n');sys.stdout.flush()".into(),
    ];
    spawn.keep_open = true;
    spawn.stream_output = true;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("large-incremental-fallback".into()),
            window_label: None,
            spawn,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let pane = created.pane_ids[0].to_string();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Capture(capture) = client
            .request(Request::Capture {
                pane: Some(pane.clone()),
                session: Some(created.session_id.to_string()),
                window: None,
                format: hl_mux::model::CaptureFormat::Text,
                trim: true,
                unwrap: false,
                since_revision: None,
                lines: None,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        if String::from_utf8_lossy(&capture.decode_bytes().unwrap()).contains("INCOMPRESSIBLE_DONE")
        {
            break;
        }
        assert!(Instant::now() < deadline, "missing incompressible output");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let Response::Capture(baseline) = client
        .request(Request::StreamPane {
            pane: pane.clone(),
            session: Some(created.session_id.to_string()),
            compressed: true,
            since_output_offset: None,
            after: None,
            require_unwatched: false,
            rows: None,
            cols: None,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let output_offset = baseline.output_offset.unwrap();
    let Response::Capture(catchup) = client
        .request(Request::StreamPane {
            pane,
            session: Some(created.session_id.to_string()),
            compressed: true,
            since_output_offset: Some(output_offset - 65_536),
            after: None,
            require_unwatched: false,
            rows: None,
            cols: None,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(
        !catchup.output_delta,
        "large incompressible catch-up should use the smaller full baseline"
    );
    assert!(catchup.transport_len() < 65_536);
}

#[tokio::test]
#[cfg_attr(windows, ignore = "runs a POSIX shell script")]
async fn stream_pane_resynchronizes_existing_output_then_streams_live_bytes() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("stream-resync".into()),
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
        .input(
            &pane,
            b"for i in $(seq 1 200); do echo baseline-output-$i; done\n",
        )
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
                since_revision: None,
                lines: None,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        let bytes = capture.decode_bytes().unwrap();
        if String::from_utf8_lossy(&bytes).contains("baseline-output-200") {
            break;
        }
        assert!(Instant::now() < deadline, "missing baseline output");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let mut outputs = client.outputs();
    let Response::Capture(baseline) = client
        .request(Request::StreamPane {
            pane: pane.to_string(),
            session: Some(created.session_id.to_string()),
            rows: Some(31),
            cols: Some(97),
            compressed: true,
            since_output_offset: None,
            after: None,
            require_unwatched: false,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let Response::Pane(info) = client
        .request(Request::InspectPane {
            target: pane.to_string(),
            session: Some(created.session_id.to_string()),
            since_revision: None,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!((info.rows, info.cols), (31, 97));
    assert!(matches!(baseline.encoding.as_deref(), Some("lz4" | "zstd")));
    let compressed_len = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        &baseline.bytes_base64,
    )
    .unwrap()
    .len();
    let baseline = baseline.decode_bytes().unwrap();
    assert!(
        compressed_len * 3 < baseline.len(),
        "stream baseline compressed to {compressed_len} of {} bytes",
        baseline.len()
    );
    assert!(
        String::from_utf8_lossy(&baseline).contains("baseline-output"),
        "stream baseline missing prior output"
    );

    let Response::Capture(compressed_baseline) = client
        .request(Request::StreamPane {
            pane: pane.to_string(),
            session: Some(created.session_id.to_string()),
            rows: None,
            cols: None,
            compressed: true,
            since_output_offset: None,
            after: None,
            require_unwatched: false,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(matches!(
        compressed_baseline.encoding.as_deref(),
        Some("lz4" | "zstd")
    ));
    let compressed_baseline = compressed_baseline.decode_bytes().unwrap();
    assert!(
        String::from_utf8_lossy(&compressed_baseline).contains("baseline-output"),
        "compressed stream baseline missing prior output"
    );

    client
        .input(&pane, b"echo live-stream-output\r")
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut streamed = Vec::new();
    loop {
        assert!(Instant::now() < deadline, "missing live streamed output");
        let chunk = tokio::time::timeout(Duration::from_secs(1), outputs.recv())
            .await
            .unwrap()
            .unwrap();
        if chunk.pane == pane.to_string() && !chunk.is_empty() {
            streamed.extend_from_slice(&chunk.bytes().unwrap());
            if String::from_utf8_lossy(&streamed).contains("live-stream-output") {
                break;
            }
        }
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "runs a python3 terminal script")]
async fn compressible_streamed_output_uses_compressed_frames_without_reordering() {
    let (_temp, client) = server_client().await;
    let mut outputs = client.outputs();
    let mut spawn = shell_spawn();
    spawn.argv = vec![
        "python3".into(),
        "-c".into(),
        "import sys,time;data=(b'compressible mux stream line \\n'*1024)+b'COMPRESSED_STREAM_DONE\\n';size=2048;[(sys.stdout.buffer.write(data[i:i+size]),sys.stdout.buffer.flush(),time.sleep(.005)) for i in range(0,len(data),size)]".into(),
    ];
    spawn.keep_open = true;
    spawn.stream_output = true;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("stream-compressed".into()),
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
    let mut streamed = Vec::new();
    let mut wire_bytes = 0usize;
    let mut compressed_frames = 0usize;
    let mut next_offset = 0u64;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(
            Instant::now() < deadline,
            "compressed stream did not finish"
        );
        let chunk = tokio::time::timeout(Duration::from_secs(1), outputs.recv())
            .await
            .unwrap()
            .unwrap();
        if chunk.pane != pane {
            continue;
        }
        let offset = chunk.offset.expect("sequenced output chunk");
        if chunk.is_empty() {
            while offset > next_offset {
                next_offset =
                    catchup_stream_output(&client, &session, &pane, next_offset, &mut streamed)
                        .await;
            }
            assert_eq!(offset, next_offset, "EOF offset skipped output");
            break;
        }
        let bytes = chunk.bytes().unwrap();
        if offset > next_offset {
            next_offset =
                catchup_stream_output(&client, &session, &pane, next_offset, &mut streamed).await;
        }
        if append_stream_overlap(&mut streamed, &mut next_offset, offset, &bytes) {
            wire_bytes += chunk.wire_bytes;
            compressed_frames += usize::from(chunk.compressed);
        }
    }
    let text = String::from_utf8_lossy(&streamed);
    assert!(text.contains("COMPRESSED_STREAM_DONE"));
    assert!(compressed_frames > 0, "compressible output stayed raw");
    assert!(
        wire_bytes * 10 < streamed.len(),
        "compressed wire bytes {} did not shrink output {}",
        wire_bytes,
        streamed.len()
    );
}

#[tokio::test]
#[cfg_attr(windows, ignore = "runs a python3 terminal script")]
async fn congested_sequenced_output_drops_with_visible_offsets_but_eof_survives() {
    let (_temp, client) = server_client().await;
    let mut outputs = client.outputs();
    let mut spawn = shell_spawn();
    spawn.argv = vec![
        "python3".into(),
        "-c".into(),
        "import sys;sys.stdout.write('congested mux stream output line \\n'*32768)".into(),
    ];
    spawn.keep_open = true;
    spawn.stream_output = true;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("stream-congestion".into()),
            window_label: None,
            spawn,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let pane = created.pane_ids[0].to_string();
    tokio::time::sleep(Duration::from_millis(300)).await;

    let mut chunks = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "missing reliable EOF chunk");
        let chunk = tokio::time::timeout(Duration::from_secs(1), outputs.recv())
            .await
            .unwrap()
            .unwrap();
        if chunk.pane == pane {
            let finished = chunk.is_empty();
            chunks.push(chunk);
            if finished {
                break;
            }
        }
    }
    assert!(chunks.len() >= 2, "missing congested output chunks");
    let first = &chunks[0];
    assert_eq!(first.offset, Some(0));
    let first_end = first.len() as u64;
    let last = chunks.last().unwrap();
    assert!(last.is_empty(), "final chunk should be reliable EOF");
    assert!(
        last.offset.unwrap() > first_end,
        "congestion did not produce a visible sequence gap: first_end={first_end} eof={:?} chunks={}",
        last.offset,
        chunks.len()
    );
}

#[tokio::test]
async fn pinned_session_viewport_ignores_other_clients_until_released() {
    use hl_mux::wire::SessionViewportMode;

    let (temp, first) = server_client().await;
    let second = MuxClient::connect_root(temp.path(), false).await.unwrap();
    let mut spawn = shell_spawn();
    spawn.resume = true;
    let Response::CreatedSession(created) = first
        .request(Request::NewSession {
            label: Some("pin-test".into()),
            window_label: None,
            spawn,
        })
        .await
        .unwrap()
    else {
        panic!("expected new session");
    };
    let session = created.session_id.to_string();
    assert!(
        first
            .request(Request::SetSessionViewport {
                session: session.clone(),
                mode: SessionViewportMode::Fixed { rows: 0, cols: 100 },
            })
            .await
            .is_err()
    );
    let Response::SessionViewport(pinned) = first
        .request(Request::SetSessionViewport {
            session: session.clone(),
            mode: SessionViewportMode::Fixed { rows: 28, cols: 92 },
        })
        .await
        .unwrap()
    else {
        panic!("expected viewport");
    };
    assert_eq!((pinned.rows, pinned.cols, pinned.fixed), (28, 92, true));

    second
        .request(Request::Attach {
            session: session.clone(),
            rows: 13,
            cols: 50,
        })
        .await
        .unwrap();
    second
        .request(Request::AttachResize {
            session: session.clone(),
            rows: 15,
            cols: 56,
        })
        .await
        .unwrap();
    let Response::Panes(panes) = first
        .request(Request::ListPanes {
            since_revision: None,
            session: Some(session.clone()),
        })
        .await
        .unwrap()
    else {
        panic!("expected pane list");
    };
    assert_eq!((panes[0].rows, panes[0].cols), (28, 92));

    first.request(Request::ServerStop).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while temp.path().join("server.json").exists() {
        assert!(Instant::now() < deadline, "server did not stop");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::spawn(run_server(temp.path().to_path_buf(), 100));
    let deadline = Instant::now() + Duration::from_secs(5);
    let restarted = loop {
        if let Ok(client) = MuxClient::connect_root(temp.path(), false).await {
            break client;
        }
        assert!(Instant::now() < deadline, "server did not restart");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let Response::SessionViewport(restored) = restarted
        .request(Request::GetSessionViewport {
            session: session.clone(),
        })
        .await
        .unwrap()
    else {
        panic!("expected viewport");
    };
    assert_eq!(
        (restored.rows, restored.cols, restored.fixed),
        (28, 92, true)
    );
    restarted
        .request(Request::SetSessionViewport {
            session: session.clone(),
            mode: SessionViewportMode::FollowClient,
        })
        .await
        .unwrap();
    restarted
        .request(Request::AttachResize {
            session: session.clone(),
            rows: 15,
            cols: 56,
        })
        .await
        .unwrap();
    let Response::Panes(panes) = restarted
        .request(Request::ListPanes {
            since_revision: None,
            session: Some(session),
        })
        .await
        .unwrap()
    else {
        panic!("expected pane list");
    };
    assert_eq!((panes[0].rows, panes[0].cols), (15, 56));
    restarted.request(Request::ServerStop).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn viewport_pins_racing_new_windows_leave_every_pane_at_the_pinned_size() {
    use hl_mux::wire::SessionViewportMode;

    let (temp, first) = server_client().await;
    let second = MuxClient::connect_root(temp.path(), false).await.unwrap();
    let Response::CreatedSession(created) = first
        .request(Request::NewSession {
            label: None,
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("expected new session");
    };
    let session = created.session_id.to_string();
    for delta in 0..6 {
        let rows = 26 + delta;
        let cols = 96 + delta;
        let (added, pinned) = tokio::join!(
            first.request(Request::CreatePane {
                session: Some(session.clone()),
                window: None,
                anchor: None,
                direction: None,
                ratio: 50,
                new_window: true,
                focus: false,
                spawn: shell_spawn(),
            }),
            second.request(Request::SetSessionViewport {
                session: session.clone(),
                mode: SessionViewportMode::Fixed { rows, cols },
            })
        );
        assert!(matches!(added.unwrap(), Response::CreatedPane(_)));
        assert!(matches!(pinned.unwrap(), Response::SessionViewport(_)));
        let Response::Panes(panes) = first
            .request(Request::ListPanes {
                since_revision: None,
                session: Some(session.clone()),
            })
            .await
            .unwrap()
        else {
            panic!("expected pane list");
        };
        assert_eq!(panes.len(), 2 + usize::from(delta));
        assert!(
            panes
                .iter()
                .all(|pane| (pane.rows, pane.cols) == (rows, cols))
        );
    }
    first.request(Request::ServerStop).await.unwrap();
}

#[tokio::test]
async fn viewport_preserves_zoomed_split_at_one_column() {
    use hl_mux::wire::SessionViewportMode;

    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: None,
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("expected new session");
    };
    let session = created.session_id.to_string();
    let Response::CreatedPane(right) = client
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
        panic!("expected split");
    };
    let pane = right.pane_ids[0].clone();
    client
        .request(Request::Zoom {
            session: Some(session.clone()),
            pane: Some(pane.to_string()),
            on: Some(true),
        })
        .await
        .unwrap();
    client
        .request(Request::SetSessionViewport {
            session: session.clone(),
            mode: SessionViewportMode::Fixed { rows: 19, cols: 1 },
        })
        .await
        .unwrap();
    let mut snapshots = client.snapshots();
    client
        .request(Request::Attach {
            session: session.clone(),
            rows: 28,
            cols: 80,
        })
        .await
        .unwrap();
    let snapshot = tokio::time::timeout(
        Duration::from_secs(4),
        snapshots.wait_for(|frame| {
            frame.as_ref().is_some_and(|snapshot| {
                (snapshot.rows, snapshot.cols) == (19, 1)
                    && snapshot
                        .panes
                        .iter()
                        .any(|candidate| candidate.id == pane && candidate.focused)
            })
        }),
    )
    .await
    .unwrap()
    .unwrap();
    {
        let snapshot = snapshot.as_ref().unwrap();
        assert_eq!(snapshot.panes.len(), 1);
        assert_eq!(
            (snapshot.panes[0].rect.rows, snapshot.panes[0].rect.cols),
            (19, 1)
        );
    }
    drop(snapshot);
    client
        .request(Request::SetSessionViewport {
            session: session.clone(),
            mode: SessionViewportMode::Fixed {
                rows: 30,
                cols: 100,
            },
        })
        .await
        .unwrap();
    client
        .request(Request::Focus {
            session: Some(session.clone()),
            target: "next".into(),
        })
        .await
        .unwrap();
    let Response::Panes(panes) = client
        .request(Request::ListPanes {
            since_revision: None,
            session: Some(session),
        })
        .await
        .unwrap()
    else {
        panic!("expected pane list");
    };
    let right = panes.iter().find(|candidate| candidate.id == pane).unwrap();
    assert_eq!((right.rows, right.cols), (30, 50));
}

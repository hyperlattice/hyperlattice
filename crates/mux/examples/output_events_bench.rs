use hl_mux::client::MuxClient;
use hl_mux::model::CaptureFormat;
use hl_mux::server::run_server;
use hl_mux::wire::{Request, Response, SpawnRequest};
use std::time::{Duration, Instant};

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
        scrollback: Some(1024),
    }
}

async fn capture(
    client: &MuxClient,
    pane: &hl_mux::model::PaneId,
    session: &str,
    since_revision: Option<String>,
) -> hl_mux::wire::CaptureResult {
    let Response::Capture(capture) = client
        .request(Request::Capture {
            pane: Some(pane.to_string()),
            session: Some(session.into()),
            window: None,
            format: CaptureFormat::Text,
            trim: true,
            unwrap: true,
            since_revision,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    capture
}

#[tokio::main]
async fn main() {
    let rounds = std::env::args()
        .nth(1)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(1000);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    tokio::spawn(run_server(root.clone(), 1024));
    let client = loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            break client;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("output-events-bench".into()),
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

    let mut events = client.events();
    let subscribe_request = Request::SubscribeEvents {
        session: Some(session.clone()),
        pane: None,
        window: None,
        all: false,
        kinds: vec!["pane_output".into()],
    };
    let subscribe_memory = serde_json::to_vec(&subscribe_request).unwrap().len()
        + serde_json::to_vec(&Response::EventsSubscribed)
            .unwrap()
            .len();
    let subscribe_started = Instant::now();
    client.request(subscribe_request).await.unwrap();
    let mut event_time = subscribe_started.elapsed();
    let mut event_memory = subscribe_memory;

    client
        .input(&pane, b"echo output-events-bench-ready\n")
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let revision = loop {
        let capture = capture(&client, &pane, &session, None).await;
        if String::from_utf8_lossy(
            &base64::Engine::decode(
                &base64::engine::general_purpose::STANDARD,
                &capture.bytes_base64,
            )
            .unwrap(),
        )
        .contains("output-events-bench-ready")
        {
            break capture.revision;
        }
        assert!(Instant::now() < deadline, "pane did not become stable");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    while events.try_recv().is_ok() {}

    let mut poll_time = Duration::ZERO;
    let mut poll_memory = 0usize;
    let mut unchanged = 0usize;
    for _ in 0..rounds {
        let started = Instant::now();
        let capture = capture(&client, &pane, &session, Some(revision.clone())).await;
        poll_time += started.elapsed();
        poll_memory += serde_json::to_vec(&capture).unwrap().len();
        unchanged += usize::from(capture.unchanged);
    }

    let mut unexpected_events = 0usize;
    for _ in 0..rounds {
        let started = Instant::now();
        while let Ok(event) = events.try_recv() {
            event_memory += serde_json::to_vec(&event).unwrap().len();
            if event.kind == "pane_output" {
                unexpected_events += 1;
            }
        }
        event_time += started.elapsed();
    }

    println!("rounds={rounds}");
    println!(
        "stable-watch conditional-poll={poll_time:?} output-events={event_time:?} speedup={:.1}x",
        poll_time.as_secs_f64() / event_time.as_secs_f64()
    );
    println!(
        "stable-watch control-memory conditional-poll={poll_memory}B output-events={event_memory}B reduction={:.1}x",
        poll_memory as f64 / event_memory as f64
    );
    println!("unchanged conditional={unchanged}/{rounds} unexpected-events={unexpected_events}");
}

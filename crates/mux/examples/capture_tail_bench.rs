use base64::Engine as _;
use hl_mux::client::MuxClient;
use hl_mux::model::CaptureFormat;
use hl_mux::server::run_server;
use hl_mux::wire::{Request, Response, SpawnRequest};
use std::time::{Duration, Instant};

fn shell_spawn(scrollback: usize) -> SpawnRequest {
    SpawnRequest {
        argv: vec!["/bin/bash".into()],
        cwd: None,
        keep_open: false,
        resume: false,
        shell: None,
        shell_none: true,
        interactive: false,
        env: Vec::new(),
        label: None,
        scrollback: Some(scrollback),
        rows: None,
        cols: None,
        stream_output: false,
        client_terminal: false,
    }
}

async fn capture(
    client: &MuxClient,
    pane: &hl_mux::model::PaneId,
    session: &str,
    since_revision: Option<String>,
    lines: Option<usize>,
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
            lines,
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
        .unwrap_or(30);
    let panes = std::env::args()
        .nth(2)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(2);
    let lines = std::env::args()
        .nth(3)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(65536);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    tokio::spawn(run_server(root.clone(), lines + 128));
    let client = loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            break client;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("capture-bench".into()),
            window_label: None,
            spawn: shell_spawn(lines + 128),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let mut pane_ids = created.pane_ids.clone();
    for _ in 1..panes {
        let Response::CreatedPane(created_pane) = client
            .request(Request::CreatePane {
                session: Some(session.clone()),
                window: None,
                anchor: None,
                direction: Some(hl_mux::model::SplitDirection::Right),
                ratio: 50,
                new_window: false,
                focus: false,
                spawn: shell_spawn(lines + 128),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        pane_ids.push(created_pane.pane_ids[0].clone());
    }
    let command = format!(
        "for i in $(seq 1 {lines}); do echo 'worker output line for polling benchmark '$i; done\n"
    );
    for pane in &pane_ids {
        client.input(pane, command.as_bytes()).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(750)).await;

    let mut revisions = Vec::new();
    for pane in &pane_ids {
        revisions.push(capture(&client, pane, &session, None, None).await.revision);
    }

    let full_started = Instant::now();
    let mut full_memory = 0usize;
    for _ in 0..rounds {
        for pane in &pane_ids {
            let capture = capture(&client, pane, &session, None, None).await;
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(&capture.bytes_base64)
                .unwrap();
            full_memory += capture.bytes_base64.len() + decoded.len();
            std::hint::black_box(decoded);
        }
    }
    let full_elapsed = full_started.elapsed();

    let tail_started = Instant::now();
    let mut tail_memory = 0usize;
    let mut tail_rows = 0usize;
    for _ in 0..rounds {
        for pane in &pane_ids {
            let capture = capture(&client, pane, &session, None, Some(100)).await;
            tail_memory += serde_json::to_vec(&capture).unwrap().len();
            tail_rows += base64::engine::general_purpose::STANDARD
                .decode(&capture.bytes_base64)
                .unwrap()
                .iter()
                .filter(|byte| **byte == b'\n')
                .count();
        }
    }
    let tail_elapsed = tail_started.elapsed();

    println!("panes={panes} lines={lines} rounds={rounds}");
    println!(
        "changed-tail baseline-capture={:?} tail-capture={:?} speedup={:.1}x",
        full_elapsed / rounds as u32,
        tail_elapsed / rounds as u32,
        full_elapsed.as_secs_f64() / tail_elapsed.as_secs_f64()
    );
    println!(
        "changed-tail working-memory baseline-capture={}B tail-capture={}B reduction={:.1}x",
        full_memory / rounds,
        tail_memory / rounds,
        (full_memory / rounds) as f64 / (tail_memory / rounds).max(1) as f64
    );
    println!("tail-rows={tail_rows}");
}

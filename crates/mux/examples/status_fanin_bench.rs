use base64::Engine as _;
use hl_mux::client::MuxClient;
use hl_mux::model::{CaptureFormat, PaneActivity};
use hl_mux::server::run_server;
use hl_mux::wire::{Request, Response, SpawnRequest};
use std::time::{Duration, Instant};

fn shell_spawn(scrollback: usize) -> SpawnRequest {
    SpawnRequest {
        argv: vec!["/bin/bash".into()],
        cwd: None,
        keep_open: false,
        shell: None,
        shell_none: true,
        interactive: false,
        env: Vec::new(),
        label: None,
        scrollback: Some(scrollback),
        resume: false,
        rows: None,
        cols: None,
        stream_output: false,
        client_terminal: false,
    }
}

#[tokio::main]
async fn main() {
    let rounds = std::env::args()
        .nth(1)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(20);
    let panes = std::env::args()
        .nth(2)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(32);
    let lines = std::env::args()
        .nth(3)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(8192);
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
            label: Some("status-fanin-bench".into()),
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
        "printf '\\033]7501;state=blocked:kind=permission:app=terraform:msg=QXBwbHk/\\033\\\\'; for i in $(seq 1 {lines}); do echo 'Do you want to approve this plan? line '$i; done\n"
    );
    for pane in &pane_ids {
        client.input(pane, command.as_bytes()).await.unwrap();
    }

    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let Response::Panes(infos) = client
            .request(Request::ListPanes {
                session: Some(session.clone()),
                since_revision: None,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        if infos.len() == panes
            && infos
                .iter()
                .all(|info| info.activity == PaneActivity::WaitingForApproval)
            && infos
                .iter()
                .all(|info| info.output_bytes > lines as u64 * 20)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "status fan-in benchmark panes were not ready: {infos:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let capture_started = Instant::now();
    let mut capture_memory = 0usize;
    let mut capture_matches = 0usize;
    for _ in 0..rounds {
        for pane in &pane_ids {
            let Response::Capture(capture) = client
                .request(Request::Capture {
                    lines: None,
                    since_revision: None,
                    pane: Some(pane.to_string()),
                    session: Some(session.clone()),
                    window: None,
                    format: CaptureFormat::Text,
                    trim: true,
                    unwrap: true,
                })
                .await
                .unwrap()
            else {
                panic!("unexpected response");
            };
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(&capture.bytes_base64)
                .unwrap();
            let text = String::from_utf8(decoded).unwrap();
            capture_memory += capture.bytes_base64.len() + text.len();
            capture_matches += usize::from(text.contains("Do you want to approve this plan?"));
        }
    }
    let capture_elapsed = capture_started.elapsed();

    let batch_started = Instant::now();
    let mut batch_memory = 0usize;
    let mut batch_matches = 0usize;
    for _ in 0..rounds {
        let Response::PaneActivities(activities) = client
            .request(Request::ListPaneActivities {
                session: Some(session.clone()),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        batch_memory += serde_json::to_vec(&activities).unwrap().len();
        batch_matches += activities
            .iter()
            .filter(|pane| {
                pane.program_records.iter().any(|record| {
                    record.state == hl_mux::model::ProgramState::Blocked
                        && record.kind == Some(hl_mux::model::ProgramBlockedKind::Permission)
                })
            })
            .count();
    }
    let batch_elapsed = batch_started.elapsed();

    let expected = rounds * panes;
    println!("panes={panes} lines={lines} rounds={rounds}");
    println!(
        "fleet-detect baseline-capture={:?} batched-status={:?} speedup={:.1}x",
        capture_elapsed / rounds as u32,
        batch_elapsed / rounds as u32,
        capture_elapsed.as_secs_f64() / batch_elapsed.as_secs_f64()
    );
    println!(
        "fleet-detect working-memory baseline-capture={}B batched-status={}B reduction={:.1}x",
        capture_memory / rounds,
        batch_memory / rounds,
        (capture_memory / rounds) as f64 / (batch_memory / rounds) as f64
    );
    println!("matches baseline={capture_matches}/{expected} batched={batch_matches}/{expected}");
}

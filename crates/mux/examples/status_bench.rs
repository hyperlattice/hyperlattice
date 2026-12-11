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
        .unwrap_or(100);
    let lines = std::env::args()
        .nth(2)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(32768);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    tokio::spawn(run_server(root.clone(), lines + 1024));
    let client = loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            break client;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("status-bench".into()),
            window_label: None,
            spawn: shell_spawn(lines + 1024),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let pane = created.pane_ids[0].clone();
    let session = created.session_id.to_string();
    let command = format!(
        "for i in $(seq 1 {lines}); do echo 'Do you want to approve this plan? line '$i; done; printf '\\033]7501;state=blocked:kind=permission:app=terraform:msg=QXBwbHk/\\033\\\\'\n"
    );
    client.input(&pane, command.as_bytes()).await.unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let Response::Pane(info) = client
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
        if info.activity == PaneActivity::WaitingForApproval
            && info.output_bytes > lines as u64 * 20
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "status benchmark pane was not ready"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let capture_started = Instant::now();
    let mut capture_memory = 0usize;
    let mut capture_matches = 0usize;
    for _ in 0..rounds {
        let Response::Capture(capture) = client
            .request(Request::Capture {
                lines: None,
                since_revision: None,
                pane: Some(pane.to_string()),
                session: Some(session.clone()),
                window: None,
                format: CaptureFormat::Text,
                trim: true,
                unwrap: false,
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
    let capture_elapsed = capture_started.elapsed();

    let inspect_started = Instant::now();
    let mut inspect_memory = 0usize;
    let mut inspect_matches = 0usize;
    for _ in 0..rounds {
        let Response::Pane(info) = client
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
        inspect_memory += serde_json::to_vec(&info).unwrap().len();
        inspect_matches += usize::from(info.program_records.iter().any(|record| {
            record.state == hl_mux::model::ProgramState::Blocked
                && record.kind == Some(hl_mux::model::ProgramBlockedKind::Permission)
        }));
    }
    let inspect_elapsed = inspect_started.elapsed();

    let capture_round = capture_elapsed / rounds as u32;
    let inspect_round = inspect_elapsed / rounds as u32;
    let capture_memory_round = capture_memory / rounds;
    let inspect_memory_round = inspect_memory / rounds;
    println!("lines={lines} rounds={rounds}");
    println!(
        "detect baseline-capture={capture_round:?} structured-inspect={inspect_round:?} speedup={:.1}x",
        capture_elapsed.as_secs_f64() / inspect_elapsed.as_secs_f64()
    );
    println!(
        "detect working-memory baseline-capture={capture_memory_round}B structured-inspect={inspect_memory_round}B reduction={:.1}x",
        capture_memory_round as f64 / inspect_memory_round as f64
    );
    println!("matches baseline={capture_matches}/{rounds} structured={inspect_matches}/{rounds}");
}

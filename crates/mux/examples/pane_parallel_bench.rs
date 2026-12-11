use hl_mux::client::MuxClient;
use hl_mux::server::run_server;
use hl_mux::wire::{Request, Response, SpawnRequest};
use std::collections::HashMap;
use std::time::{Duration, Instant};

fn shell_spawn() -> SpawnRequest {
    SpawnRequest {
        argv: vec!["/bin/bash".into()],
        cwd: None,
        keep_open: true,
        resume: false,
        shell: None,
        shell_none: true,
        interactive: false,
        env: Vec::new(),
        label: None,
        scrollback: Some(0),
        rows: Some(24),
        cols: Some(80),
        stream_output: true,
    }
}

async fn connect(root: &std::path::Path) -> MuxClient {
    for _ in 0..100 {
        if let Ok(client) = MuxClient::connect_root(root, false).await {
            return client;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("mux server did not start");
}

#[tokio::main]
async fn main() {
    let panes = std::env::args()
        .nth(1)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(8);
    let bytes_per_pane = std::env::args()
        .nth(2)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(256 * 1024);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    tokio::spawn(run_server(root.clone(), 1000));
    let client = connect(&root).await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("parallel-output-bench".into()),
            window_label: None,
            spawn: shell_spawn(),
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
                direction: None,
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
        pane_ids.push(created_pane.pane_ids[0].clone());
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let command = format!(
        "python3 -c \"import sys;sys.stdout.write('x'*{});sys.stdout.write('PARALLEL_' 'DONE\\\\n')\"\n",
        bytes_per_pane
    );
    let mut outputs = client.outputs();
    let started = Instant::now();
    for pane in &pane_ids {
        client.input(pane, command.as_bytes()).await.unwrap();
    }
    let pane_names: Vec<String> = pane_ids.iter().map(ToString::to_string).collect();
    let mut pending: HashMap<String, Vec<u8>> = pane_names
        .iter()
        .map(|pane| (pane.clone(), Vec::new()))
        .collect();
    let mut received_bytes = 0usize;
    while !pending.is_empty() {
        let Some(chunk) = tokio::time::timeout(Duration::from_secs(30), outputs.recv())
            .await
            .expect("parallel output timed out")
        else {
            panic!("output stream closed");
        };
        let Some(tail) = pending.get_mut(&chunk.pane) else {
            continue;
        };
        let Some(bytes) = chunk.bytes() else {
            continue;
        };
        received_bytes += bytes.len();
        tail.extend_from_slice(&bytes);
        if tail.len() > 128 {
            let extra = tail.len() - 128;
            tail.drain(..extra);
        }
        if String::from_utf8_lossy(tail).contains("PARALLEL_DONE") {
            pending.remove(&chunk.pane);
        }
    }
    let elapsed = started.elapsed();
    let expected = bytes_per_pane * panes;
    println!(
        "panes={} bytes-per-pane={} received={} wall={:?} aggregate={:.1}MB/s",
        panes,
        bytes_per_pane,
        received_bytes,
        elapsed,
        received_bytes as f64 / elapsed.as_secs_f64() / 1e6
    );
    println!(
        "output-efficiency received/expected={:.2}x wall-per-pane={:?}",
        received_bytes as f64 / expected as f64,
        elapsed / panes as u32
    );
    let _ = client
        .request(Request::KillSessions {
            targets: vec![session],
        })
        .await;
}

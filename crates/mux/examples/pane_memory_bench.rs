use hl_mux::client::MuxClient;
use hl_mux::server::run_server;
use hl_mux::wire::{Request, Response, SpawnRequest};
use std::time::Duration;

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
        stream_output: false,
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

async fn server_memory(client: &MuxClient) -> u64 {
    let Response::ServerStatus(status) = client.request(Request::ServerStatus).await.unwrap()
    else {
        panic!("unexpected response");
    };
    status.memory_bytes.unwrap_or(0)
}

#[tokio::main]
async fn main() {
    let panes = std::env::args()
        .nth(1)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(100)
        .max(2);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    tokio::spawn(run_server(root.clone(), 1000));
    let client = connect(&root).await;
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
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    let before = server_memory(&client).await;
    for _ in 1..panes {
        let Response::CreatedPane(_) = client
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
    }
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    let after = server_memory(&client).await;
    let measured = panes.saturating_sub(1).max(1) as u64;
    let delta = after.saturating_sub(before);
    println!(
        "panes={panes} before={before}B after={after}B delta={delta}B per-added-pane={}B",
        delta / measured
    );
    if std::env::var_os("HL_MEMORY_PAUSE").is_some() {
        eprintln!("memory-pid={}", std::process::id());
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}

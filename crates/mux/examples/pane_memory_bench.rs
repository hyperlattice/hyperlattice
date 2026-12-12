use hl_mux::client::MuxClient;
use hl_mux::server::run_server;
use hl_mux::wire::{Request, Response, SpawnRequest};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, Stats};
use std::alloc::System;
use std::time::Duration;

#[global_allocator]
static GLOBAL_ALLOCATOR: &stats_alloc::StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

fn net_heap_bytes(stats: Stats) -> usize {
    stats.bytes_allocated - stats.bytes_deallocated
}

fn shell_spawn(stream_output: bool) -> SpawnRequest {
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
        stream_output,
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

fn process_threads() -> u64 {
    let output = std::process::Command::new("/bin/ps")
        .args(["-M", "-p", &std::process::id().to_string()])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .count()
        .saturating_sub(1) as u64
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
    let stream_output = std::env::args()
        .nth(2)
        .is_some_and(|value| value == "stream");
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    tokio::spawn(run_server(root.clone(), 1000));
    let client = connect(&root).await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: None,
            window_label: None,
            spawn: shell_spawn(stream_output),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let before = server_memory(&client).await;
    let before_threads = process_threads();
    let heap_region = Region::new(GLOBAL_ALLOCATOR);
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
                spawn: shell_spawn(stream_output),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let after = server_memory(&client).await;
    let after_threads = process_threads();
    let measured = panes.saturating_sub(1).max(1) as u64;
    let delta = after.saturating_sub(before);
    let heap_stats = heap_region.change();
    let heap_delta = net_heap_bytes(heap_stats) as u64;
    println!(
        "panes={panes} stream={stream_output} before={before}B after={after}B delta={delta}B per-added-pane={}B heap-delta={heap_delta}B heap-per-added-pane={}B threads={before_threads}->{after_threads} heap-stats={heap_stats:?}",
        delta / measured,
        heap_delta / measured
    );
    if std::env::var_os("HL_MEMORY_PAUSE").is_some() {
        eprintln!("memory-pid={}", std::process::id());
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}

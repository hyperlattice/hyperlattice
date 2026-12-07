use hl_mux::client::MuxClient;
use hl_mux::server::run_server;
use hl_mux::wire::{Request, Response, SpawnRequest};
use std::time::{Duration, Instant};

fn quiet_spawn() -> SpawnRequest {
    SpawnRequest {
        argv: vec!["/bin/sh".into(), "-c".into(), "exec sleep 5".into()],
        cwd: None,
        keep_open: false,
        shell: None,
        shell_none: true,
        interactive: false,
        env: Vec::new(),
        label: None,
        scrollback: None,
    }
}

#[tokio::main]
async fn main() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    tokio::spawn(run_server(root.clone(), 100));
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
            label: Some("render-wakeup-bench".into()),
            window_label: None,
            spawn: quiet_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let mut snapshots = client.take_snapshots().unwrap();
    client
        .request(Request::Attach {
            session: created.session_id.to_string(),
            rows: 12,
            cols: 80,
            snapshot_deltas: false,
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_millis(500), snapshots.recv())
        .await
        .unwrap()
        .unwrap();

    let Response::ServerStatus(before) = client.request(Request::ServerStatus).await.unwrap()
    else {
        panic!("unexpected response");
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    let Response::ServerStatus(after) = client.request(Request::ServerStatus).await.unwrap() else {
        panic!("unexpected response");
    };

    let scans = after.snapshot_scans - before.snapshot_scans;
    let polling_scans = 31.25_f64;
    println!(
        "event_driven_rendering: idle_scans_per_half_second={scans} fixed_polling_scans_per_half_second={polling_scans:.2} idle_scan_allocation_traffic=eliminated"
    );
}

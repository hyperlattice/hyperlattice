//! Compare scan-based shell rediscovery with exact mux-session/pane reattachment.
//!
//! The target pane emits 80 varied shell lines and retains scrollback before timing is
//! measured so the exact path cannot win merely by restoring an empty or compressible
//! terminal.

use hl_mux::client::MuxClient;
use hl_mux::model::PaneStatus;
use hl_mux::server::run_server;
use hl_mux::wire::{Request, Response, SpawnRequest};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use std::alloc::System;
use std::time::{Duration, Instant};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

const SESSION_LABEL: &str = "hyperlattice-shell-local";

struct TargetWorkload {
    scrollback: usize,
    command: &'static str,
}

const PRIMARY_WORKLOAD: TargetWorkload = TargetWorkload {
    scrollback: 200,
    command: "i=0; while [ $i -lt 80 ]; do echo \"restore benchmark line $i $RANDOM $RANDOM $((i*i))\"; i=$((i+1)); done; exec sleep 30",
};

const HOLDOUT_WORKLOAD: TargetWorkload = TargetWorkload {
    scrollback: 97,
    command: "i=0; while [ $i -lt 47 ]; do printf '\\033[1;31mholdout %s\\033[0m unicode café λ %s plain-tail\\n' \"$i\" \"$((i*i+i))\"; i=$((i+1)); done; exec sleep 30",
};

fn spawn_request(index: usize, target: bool, workload: &TargetWorkload) -> SpawnRequest {
    SpawnRequest {
        argv: if target {
            vec!["/bin/sh".into(), "-c".into(), workload.command.into()]
        } else {
            vec!["sleep".into(), "30".into()]
        },
        cwd: None,
        keep_open: true,
        resume: false,
        shell: None,
        shell_none: true,
        interactive: false,
        env: Vec::new(),
        label: Some(if target {
            "tui-shell:/tmp/project".into()
        } else {
            format!("tui-shell:/tmp/other-{index}")
        }),
        scrollback: Some(workload.scrollback),
        rows: None,
        cols: None,
        stream_output: false,
    }
}

async fn create_sessions(
    client: &MuxClient,
    count: usize,
    target_index: usize,
    workload: &TargetWorkload,
) -> (String, String) {
    let mut target = None;
    for index in 0..count {
        let Response::CreatedSession(created) = client
            .request(Request::NewSession {
                label: Some(SESSION_LABEL.into()),
                window_label: None,
                spawn: spawn_request(index, index == target_index, workload),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected create response");
        };
        if index == target_index {
            target = Some((
                created.session_id.to_string(),
                created.pane_ids[0].to_string(),
            ));
        }
    }
    target.unwrap()
}

async fn stream_exact(client: &MuxClient, session: &str, pane: &str, require_unwatched: bool) {
    let Response::Capture(_) = client
        .request(Request::StreamPane {
            pane: pane.into(),
            session: Some(session.into()),
            rows: Some(24),
            cols: Some(80),
            compressed: true,
            since_output_offset: None,
            after: None,
            require_unwatched,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected stream response");
    };
}

async fn scan_restore(client: &MuxClient) {
    let Response::Sessions(sessions) = client.request(Request::ListSessions).await.unwrap() else {
        panic!("unexpected session list response");
    };
    let mut found = None;
    for session in sessions
        .iter()
        .filter(|session| session.label.as_deref() == Some(SESSION_LABEL))
    {
        let Response::Panes(panes) = client
            .request(Request::ListPanes {
                session: Some(session.id.to_string()),
                since_revision: None,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected pane list response");
        };
        for pane in panes {
            if matches!(pane.status, PaneStatus::Running)
                && pane.output_subscribers == 0
                && pane.label.as_deref() == Some("tui-shell:/tmp/project")
                && found.is_none()
            {
                found = Some((session.id.to_string(), pane.id.to_string()));
            }
        }
    }
    let (session, pane) = found.expect("scan did not find target pane");
    stream_exact(client, &session, &pane, false).await;
}

async fn exact_restore(client: &MuxClient, session: &str, pane: &str) {
    stream_exact(client, session, pane, true).await;
}

async fn wait_unwatched(client: &MuxClient, session: &str, pane: &str) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let Response::Pane(info) = client
            .request(Request::InspectPane {
                target: pane.into(),
                session: Some(session.into()),
                since_revision: None,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected inspect response");
        };
        if info.output_subscribers == 0 {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "stream subscriber did not detach"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn median(mut values: Vec<u128>) -> u128 {
    values.sort_unstable();
    values[values.len() / 2]
}

async fn connect_benchmark_client(root: &std::path::Path) -> MuxClient {
    MuxClient::connect_root(root, false).await.unwrap()
}

async fn measure_scan(root: &std::path::Path) -> (u128, u128) {
    let client = connect_benchmark_client(root).await;
    let region = Region::new(GLOBAL);
    let start = Instant::now();
    scan_restore(&client).await;
    let elapsed = start.elapsed().as_nanos();
    let allocated = region.change().bytes_allocated as u128;
    let _ = client.detach().await;
    drop(client);
    (elapsed, allocated)
}

async fn measure_exact(root: &std::path::Path, session: &str, pane: &str) -> (u128, u128) {
    let client = connect_benchmark_client(root).await;
    let region = Region::new(GLOBAL);
    let start = Instant::now();
    exact_restore(&client, session, pane).await;
    let elapsed = start.elapsed().as_nanos();
    let allocated = region.change().bytes_allocated as u128;
    let _ = client.detach().await;
    drop(client);
    (elapsed, allocated)
}

async fn bench_size(
    count: usize,
    position: usize,
    rounds: usize,
    workload_name: &str,
    workload: &TargetWorkload,
) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    tokio::spawn(run_server(root.clone(), 1024));
    let client = loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            break client;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    let (session, pane) = create_sessions(&client, count, position.min(count - 1), workload).await;
    scan_restore(&client).await;
    let _ = client.detach().await;
    drop(client);
    let monitor = connect_benchmark_client(&root).await;
    wait_unwatched(&monitor, &session, &pane).await;

    let mut scan_times = Vec::new();
    let mut scan_allocs = Vec::new();
    let mut exact_times = Vec::new();
    let mut exact_allocs = Vec::new();
    for round in 0..rounds * 2 {
        let scan_first = round % 2 == 0;
        for scan in [scan_first, !scan_first] {
            let (elapsed, allocated) = if scan {
                measure_scan(&root).await
            } else {
                measure_exact(&root, &session, &pane).await
            };
            wait_unwatched(&monitor, &session, &pane).await;
            if round >= rounds {
                if scan {
                    scan_times.push(elapsed);
                    scan_allocs.push(allocated);
                } else {
                    exact_times.push(elapsed);
                    exact_allocs.push(allocated);
                }
            }
        }
    }
    let scan_ns = median(scan_times);
    let exact_ns = median(exact_times);
    let scan_alloc = median(scan_allocs);
    let exact_alloc = median(exact_allocs);
    println!(
        "workload={workload_name} sessions={count} position={position} scan_ns={scan_ns} exact_ns={exact_ns} speedup={:.2}x scan_allocated_bytes={scan_alloc} exact_allocated_bytes={exact_alloc} allocation_reduction={:.2}x",
        scan_ns as f64 / exact_ns.max(1) as f64,
        scan_alloc as f64 / exact_alloc.max(1) as f64,
    );
    let _ = monitor.request(Request::ServerStop).await;
    drop(monitor);
    tokio::time::sleep(Duration::from_millis(25)).await;
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let rounds = std::env::args()
        .nth(1)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(9)
        .max(3);
    let holdout = std::env::args().nth(2).as_deref() == Some("holdout");
    if holdout {
        for (count, position) in [(25, 3), (300, 177)] {
            bench_size(count, position, rounds, "holdout", &HOLDOUT_WORKLOAD).await;
        }
    } else {
        for (count, position) in [(1, 0), (10, 4), (100, 49), (200, 100), (450, 224)] {
            bench_size(count, position, rounds, "primary", &PRIMARY_WORKLOAD).await;
        }
    }
}

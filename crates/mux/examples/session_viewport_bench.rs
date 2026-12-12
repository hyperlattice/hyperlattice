//! Measures request latency and allocation traffic for viewer resize bursts.
//! Uses the same daemon, protocol and real PTYs in fixed and follower modes.
use hl_mux::client::MuxClient;
use hl_mux::model::SplitDirection;
use hl_mux::server::run_server;
use hl_mux::wire::{Request, Response, SessionViewportMode, SpawnRequest};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use std::alloc::System;
use std::path::Path;
use std::time::{Duration, Instant};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

fn spawn() -> SpawnRequest {
    SpawnRequest {
        argv: vec!["/bin/sh".into()],
        cwd: None,
        keep_open: false,
        resume: false,
        shell: None,
        shell_none: true,
        interactive: false,
        env: vec![],
        label: None,
        scrollback: Some(40),
        rows: None,
        cols: None,
        stream_output: false,
    }
}

async fn connect(root: &Path) -> MuxClient {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(client) = MuxClient::connect_root(root, false).await {
            return client;
        }
        assert!(Instant::now() < until, "server did not start");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn size(i: usize, workload: usize) -> (u16, u16) {
    match workload {
        // Duplicate terminal events, occasional real change.
        0 => {
            if i % 24 < 12 {
                (30, 100)
            } else {
                (31, 102)
            }
        }
        // Mixed viewports across a laptop, a desktop, and two splits.
        1 => [(24, 80), (42, 144), (18, 57), (37, 119), (25, 92)][i % 5],
        // Holdout: short drags, pauses, and a change of viewer.
        _ => {
            let drag = (i % 32).min(9) as u16;
            let (rows, cols) = [(22, 68), (39, 134), (30, 103)][(i / 32) % 3];
            (rows + drag / 3, cols + drag * 2)
        }
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let isolate = match std::env::args().nth(1).as_deref() {
        None => None,
        Some("holdout-fixed") => Some(true),
        Some("holdout-follow") => Some(false),
        Some(_) => panic!("expected holdout-fixed or holdout-follow"),
    };
    let rounds = if isolate.is_some() { 1 } else { 7 };
    let counts: &[usize] = if isolate.is_some() {
        &[11]
    } else {
        &[1, 8, 24]
    };
    let workloads = if isolate.is_some() { 2..3 } else { 0..2 };
    let requests = 240;
    println!("panes,workload,round,mode,p50_us,p95_us,alloc_bytes_per_request");
    for &total in counts {
        let root = tempfile::tempdir().unwrap();
        let server = tokio::spawn(run_server(root.path().to_path_buf(), 40));
        let first = connect(root.path()).await;
        let second = connect(root.path()).await;
        let Response::CreatedSession(created) = first
            .request(Request::NewSession {
                label: Some("bench".into()),
                window_label: None,
                spawn: spawn(),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected new session response");
        };
        let session = created.session_id.to_string();
        for pane in 1..total {
            first
                .request(Request::CreatePane {
                    session: Some(session.clone()),
                    window: None,
                    anchor: None,
                    direction: Some(SplitDirection::Right),
                    ratio: 50,
                    new_window: pane % 4 == 0,
                    focus: true,
                    spawn: spawn(),
                })
                .await
                .unwrap();
        }

        for workload in workloads.clone() {
            for round in 0..rounds {
                for fixed in [round % 2 != 0, round % 2 == 0] {
                    if isolate.is_some_and(|only| only != fixed) {
                        continue;
                    }
                    let mode = if fixed {
                        SessionViewportMode::Fixed {
                            rows: 30,
                            cols: 100,
                        }
                    } else {
                        SessionViewportMode::FollowClient
                    };
                    first
                        .request(Request::SetSessionViewport {
                            session: session.clone(),
                            mode,
                        })
                        .await
                        .unwrap();
                    let mut latencies = Vec::with_capacity(requests);
                    let mut region = Region::new(GLOBAL);
                    for i in 0..requests + 24 {
                        if i == 24 {
                            region.reset();
                        }
                        let (rows, cols) = size(i, workload);
                        let call = Request::AttachResize {
                            session: session.clone(),
                            rows,
                            cols,
                        };
                        let client = if (i / 5) % 2 == 0 { &first } else { &second };
                        let start = Instant::now();
                        assert!(matches!(
                            client.request(call).await.unwrap(),
                            Response::Done
                        ));
                        if i >= 24 {
                            latencies.push(start.elapsed().as_secs_f64() * 1e6);
                        }
                    }
                    let allocated = region.change().bytes_allocated as f64 / requests as f64;
                    let Response::SessionViewport(last) = first
                        .request(Request::GetSessionViewport {
                            session: session.clone(),
                        })
                        .await
                        .unwrap()
                    else {
                        panic!("unexpected viewport response");
                    };
                    let expected = if fixed {
                        (30, 100)
                    } else {
                        size(requests + 23, workload)
                    };
                    assert_eq!(
                        (last.rows, last.cols, last.fixed),
                        (expected.0, expected.1, fixed)
                    );
                    let Response::Panes(panes) = first
                        .request(Request::ListPanes {
                            since_revision: None,
                            session: Some(session.clone()),
                        })
                        .await
                        .unwrap()
                    else {
                        panic!("unexpected pane list");
                    };
                    assert_eq!(panes.len(), total);
                    assert!(panes.iter().all(|pane| pane.rows == expected.0));

                    latencies.sort_unstable_by(f64::total_cmp);
                    let mode = if fixed { "fixed" } else { "follow" };
                    println!(
                        "{total},{workload},{round},{mode},{:.2},{:.2},{allocated:.1}",
                        latencies[(requests - 1) / 2],
                        latencies[(requests * 95).div_ceil(100) - 1],
                    );
                }
            }
        }

        first.request(Request::ServerStop).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
    if isolate.is_some()
        && let Ok(status) = std::fs::read_to_string("/proc/self/status")
        && let Some(line) = status.lines().find(|line| line.starts_with("VmHWM:"))
    {
        eprintln!("{line}");
    }
}

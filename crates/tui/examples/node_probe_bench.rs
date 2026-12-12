use hl_mux::client::MuxClient;
use hl_mux::wire::{Request, Response, SpawnRequest};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region};
use std::future::Future;
use std::hint::black_box;
use std::time::Instant;

#[global_allocator]
static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> = &INSTRUMENTED_SYSTEM;

#[derive(Clone, Copy, Default)]
struct Measurement {
    nanoseconds: f64,
    allocations: f64,
    bytes_allocated: f64,
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_unstable_by(|left, right| left.total_cmp(right));
    values[values.len() / 2]
}

async fn measure<T, Fut>(iterations: usize, mut operation: impl FnMut() -> Fut) -> Measurement
where
    Fut: Future<Output = T>,
{
    black_box(operation().await);
    let mut samples = Vec::new();
    for _ in 0..3 {
        let mut total = Measurement::default();
        for _ in 0..iterations {
            let region = Region::new(GLOBAL);
            let started = Instant::now();
            let output = operation().await;
            total.nanoseconds += started.elapsed().as_nanos() as f64;
            let stats = region.change();
            total.allocations += stats.allocations as f64;
            total.bytes_allocated += stats.bytes_allocated as f64;
            black_box(output);
        }
        samples.push(Measurement {
            nanoseconds: total.nanoseconds / iterations as f64,
            allocations: total.allocations / iterations as f64,
            bytes_allocated: total.bytes_allocated / iterations as f64,
        });
    }
    let mut nanoseconds = samples
        .iter()
        .map(|sample| sample.nanoseconds)
        .collect::<Vec<_>>();
    let mut allocations = samples
        .iter()
        .map(|sample| sample.allocations)
        .collect::<Vec<_>>();
    let mut bytes_allocated = samples
        .iter()
        .map(|sample| sample.bytes_allocated)
        .collect::<Vec<_>>();
    Measurement {
        nanoseconds: median(&mut nanoseconds),
        allocations: median(&mut allocations),
        bytes_allocated: median(&mut bytes_allocated),
    }
}

fn shell_spawn() -> SpawnRequest {
    SpawnRequest {
        argv: vec!["/bin/sleep".into(), "3600".into()],
        cwd: None,
        keep_open: false,
        resume: false,
        shell: None,
        shell_none: true,
        interactive: false,
        env: Vec::new(),
        label: None,
        scrollback: None,
        rows: None,
        cols: None,
        stream_output: false,
    }
}

fn main() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (_temp, client, session_ids) = runtime.block_on(async {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("mux");
        std::fs::create_dir_all(&root).unwrap();
        tokio::spawn(hl_mux::server::run_server(root.clone(), 4096));
        let client = loop {
            if let Ok(client) = MuxClient::connect_root(&root, false).await {
                break client;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        };

        let mut session_ids = Vec::new();
        for index in 0..64 {
            let Response::CreatedSession(created) = client
                .request(Request::NewSession {
                    label: Some(format!("bench-{index}")),
                    window_label: None,
                    spawn: shell_spawn(),
                })
                .await
                .unwrap()
            else {
                panic!("unexpected new-session response");
            };
            session_ids.push(created.session_id.to_string());
        }
        for session in session_ids.iter().take(16) {
            for _ in 0..3 {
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
                    panic!("unexpected create-pane response");
                };
            }
        }
        (temp, client, session_ids)
    });

    let session_count = runtime.block_on(async {
        match client.request(Request::ListSessions).await.unwrap() {
            Response::Sessions(sessions) => sessions.len(),
            _ => panic!("unexpected session-list response"),
        }
    });
    assert_eq!(session_count, 64);
    let pane_count = runtime.block_on(async {
        match client.request(Request::ListSessions).await.unwrap() {
            Response::Sessions(sessions) => {
                sessions.iter().map(|session| session.panes).sum::<usize>()
            }
            _ => panic!("unexpected session-list response"),
        }
    });
    assert_eq!(pane_count, 112);

    let iterations = 300;
    let detailed = runtime.block_on(measure(iterations, || async {
        tokio::join!(
            client.request(Request::ServerStatus),
            client.request(Request::ListSessionsConditional { since_revision: 0 })
        )
    }));
    let status_only = runtime.block_on(measure(iterations, || client.request(Request::NodeStatus)));
    let ping = runtime.block_on(measure(iterations, || client.request(Request::Ping)));
    let root = _temp.path().join("mux");
    let fresh_status = runtime.block_on(measure(iterations, || async {
        let fresh = MuxClient::connect_root(&root, false).await.unwrap();
        fresh.request(Request::NodeStatus).await.unwrap()
    }));
    println!(
        "node_probe_node_status_vs_catalog: sessions=64 panes=112 iterations={iterations}x3 detailed_ns={:.0} status_ns={:.0} ping_ns={:.0} fresh_status_ns={:.0} status_speedup={:.1}x persistent_connection_speedup={:.1}x detailed_allocs={:.1} status_allocs={:.1} ping_allocs={:.1} allocation_count_reduction={:.1}x detailed_bytes={:.0} status_bytes={:.0} ping_bytes={:.0} allocation_byte_reduction={:.1}x",
        detailed.nanoseconds,
        status_only.nanoseconds,
        ping.nanoseconds,
        fresh_status.nanoseconds,
        detailed.nanoseconds / status_only.nanoseconds,
        fresh_status.nanoseconds / status_only.nanoseconds,
        detailed.allocations,
        status_only.allocations,
        ping.allocations,
        detailed.allocations / status_only.allocations.max(1.0),
        detailed.bytes_allocated,
        status_only.bytes_allocated,
        ping.bytes_allocated,
        detailed.bytes_allocated / status_only.bytes_allocated.max(1.0),
    );

    runtime.block_on(async {
        let _ = client
            .request(Request::KillSessions {
                targets: session_ids,
            })
            .await;
        let _ = client.request(Request::ServerStop).await;
    });
}

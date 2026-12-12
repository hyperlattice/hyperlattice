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
    retained_bytes: f64,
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
            // The response is still alive here, so this is retained heap growth
            // attributable to the probe rather than gross allocation traffic.
            total.retained_bytes += stats
                .bytes_allocated
                .saturating_sub(stats.bytes_deallocated) as f64;
            black_box(output);
        }
        samples.push(Measurement {
            nanoseconds: total.nanoseconds / iterations as f64,
            allocations: total.allocations / iterations as f64,
            bytes_allocated: total.bytes_allocated / iterations as f64,
            retained_bytes: total.retained_bytes / iterations as f64,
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
    let mut retained_bytes = samples
        .iter()
        .map(|sample| sample.retained_bytes)
        .collect::<Vec<_>>();
    Measurement {
        nanoseconds: median(&mut nanoseconds),
        allocations: median(&mut allocations),
        bytes_allocated: median(&mut bytes_allocated),
        retained_bytes: median(&mut retained_bytes),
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

async fn add_sessions(
    client: &MuxClient,
    session_ids: &mut Vec<String>,
    target_sessions: usize,
    extra_panes: &mut usize,
    target_extra_panes: usize,
) {
    while session_ids.len() < target_sessions {
        let index = session_ids.len();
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

    while *extra_panes < target_extra_panes {
        let spread = session_ids.len().min(32);
        let session = session_ids[*extra_panes % spread].clone();
        let Response::CreatedPane(_) = client
            .request(Request::CreatePane {
                session: Some(session),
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
        *extra_panes += 1;
    }
}

fn session_counts(client: &MuxClient, runtime: &tokio::runtime::Runtime) -> (usize, usize) {
    runtime.block_on(async {
        match client.request(Request::ListSessions).await.unwrap() {
            Response::Sessions(sessions) => (
                sessions.len(),
                sessions.iter().map(|session| session.panes).sum::<usize>(),
            ),
            _ => panic!("unexpected session-list response"),
        }
    })
}

fn main() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _temp = tempfile::tempdir().unwrap();
    let root = _temp.path().join("mux");
    std::fs::create_dir_all(&root).unwrap();
    let server_root = root.clone();
    let server_thread = std::thread::spawn(move || {
        let server_runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        if let Err(error) = server_runtime.block_on(hl_mux::server::run_server(server_root, 4096)) {
            eprintln!("benchmark mux server failed: {error}");
        }
    });
    let client = runtime.block_on(async {
        loop {
            if let Ok(client) = MuxClient::connect_root(&root, false).await {
                break client;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    });

    let scales = [
        (8_usize, 2_usize, 300_usize),
        (64, 48, 300),
        (256, 64, 150),
        (1024, 64, 75),
    ];
    let mut session_ids = Vec::new();
    let mut extra_panes = 0;

    for (target_sessions, target_extra_panes, iterations) in scales {
        runtime.block_on(add_sessions(
            &client,
            &mut session_ids,
            target_sessions,
            &mut extra_panes,
            target_extra_panes,
        ));
        let (session_count, pane_count) = session_counts(&client, &runtime);
        assert_eq!(session_count, target_sessions);
        assert_eq!(pane_count, target_sessions + target_extra_panes);

        let detailed = runtime.block_on(measure(iterations, || async {
            tokio::join!(
                client.request(Request::ServerStatus),
                client.request(Request::ListSessionsConditional { since_revision: 0 })
            )
        }));
        let status_only =
            runtime.block_on(measure(iterations, || client.request(Request::NodeStatus)));
        let ping = runtime.block_on(measure(iterations, || client.request(Request::Ping)));
        let fresh_status = runtime.block_on(measure(iterations, || async {
            let fresh = MuxClient::connect_root(&root, false).await.unwrap();
            fresh.request(Request::NodeStatus).await.unwrap()
        }));
        let retained_byte_reduction = if status_only.retained_bytes >= 1.0 {
            format!(
                "{:.1}x",
                detailed.retained_bytes / status_only.retained_bytes
            )
        } else {
            "unbounded-below-measurement".to_owned()
        };
        println!(
            "node_probe_scale: sessions={session_count} panes={pane_count} iterations={iterations}x3 status_mode=compact_after_first_full detailed_ns={:.0} status_ns={:.0} ping_ns={:.0} fresh_status_ns={:.0} status_speedup={:.1}x persistent_connection_speedup={:.1}x detailed_allocs={:.1} status_allocs={:.1} ping_allocs={:.1} allocation_count_reduction={:.1}x detailed_bytes={:.0} status_bytes={:.0} ping_bytes={:.0} allocation_byte_reduction={:.1}x detailed_retained_bytes={:.0} status_retained_bytes={:.0} retained_byte_reduction={}",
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
            detailed.retained_bytes,
            status_only.retained_bytes,
            retained_byte_reduction,
        );
    }

    runtime.block_on(async {
        let _ = client
            .request(Request::KillSessions {
                targets: session_ids,
            })
            .await;
        let _ = client.request(Request::ServerStop).await;
    });
    let _ = server_thread.join();
}

use hl_mux::model::{CommandSpec, Layout, PaneId, SessionId, SplitAxis, WindowId};
use serde::Serialize;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use std::alloc::System;
use std::hint::black_box;
use std::time::Instant;

#[global_allocator]
static GLOBAL_ALLOCATOR: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

#[derive(Serialize)]
struct BenchFleet {
    sessions: Vec<BenchSession>,
}

#[derive(Serialize)]
struct BenchSession {
    magic: u32,
    version: u32,
    id: SessionId,
    label: Option<String>,
    active_window: u64,
    revision: u64,
    rows: u16,
    cols: u16,
    windows: Vec<BenchWindow>,
    panes: Vec<BenchPane>,
}

#[derive(Serialize)]
struct BenchWindow {
    id: WindowId,
    label: Option<String>,
    layout: Layout,
    focused: PaneId,
    previous_focused: Option<PaneId>,
    zoomed: Option<PaneId>,
}

#[derive(Serialize)]
struct BenchPane {
    id: PaneId,
    label: Option<String>,
    cwd: Option<String>,
    command: CommandSpec,
    keep_open: bool,
    scrollback: Option<usize>,
    input_locked: bool,
    running: bool,
}

fn chained_layout(panes: &[PaneId]) -> Layout {
    if panes.len() == 1 {
        return Layout::Pane(panes[0].clone());
    }
    Layout::Split {
        axis: SplitAxis::Horizontal,
        ratio: 50,
        first: Box::new(Layout::Pane(panes[0].clone())),
        second: Box::new(chained_layout(&panes[1..])),
    }
}

fn bench_fleet(sessions: usize, panes_per_session: usize) -> BenchFleet {
    let sessions = (0..sessions)
        .map(|session_index| {
            let pane_ids: Vec<PaneId> = (0..panes_per_session).map(|_| PaneId::new()).collect();
            let layout = chained_layout(&pane_ids);
            let window_id = WindowId::new();
            let panes = pane_ids
                .iter()
                .enumerate()
                .map(|(pane_index, id)| BenchPane {
                    id: id.clone(),
                    label: Some(format!("worker-{session_index}-{pane_index}")),
                    cwd: Some(format!("/tmp/hyperlattice/project-{session_index}")),
                    command: CommandSpec {
                        argv: vec![
                            "hyperlattice".into(),
                            "exec".into(),
                            "--session".into(),
                            format!("worker-{session_index}-{pane_index}"),
                        ],
                        shell: Some("/bin/bash".into()),
                        shell_none: false,
                        interactive: false,
                        env: vec![
                            "HYPERLATTICE_RUN_ID=run-benchmark".into(),
                            "HYPERLATTICE_WORKER_ID=worker".into(),
                        ],
                    },
                    keep_open: true,
                    scrollback: Some(2_000),
                    input_locked: false,
                    running: true,
                })
                .collect();
            BenchSession {
                magic: 0x484c4d53,
                version: 1,
                id: SessionId::new(),
                label: Some(format!("restore-bench-{session_index}")),
                active_window: 0,
                revision: 42,
                rows: 48,
                cols: 160,
                windows: vec![BenchWindow {
                    id: window_id,
                    label: Some("main".into()),
                    layout,
                    focused: pane_ids[0].clone(),
                    previous_focused: pane_ids.get(1).cloned(),
                    zoomed: None,
                }],
                panes,
            }
        })
        .collect();
    BenchFleet { sessions }
}

struct Measurement {
    avg_ns: f64,
    payload_bytes: usize,
    allocated_bytes_per_mutation: usize,
}

fn measure(mut iterations: usize, mut operation: impl FnMut() -> Vec<u8>) -> Measurement {
    iterations = iterations.max(1);
    let mut payload_bytes = black_box(&mut operation)().len();
    let mut allocated_bytes = 0_u128;
    let started = Instant::now();
    for _ in 0..iterations {
        let region = Region::new(GLOBAL_ALLOCATOR);
        let bytes = black_box(&mut operation)();
        allocated_bytes += u128::try_from(region.change().bytes_allocated).unwrap_or(0);
        payload_bytes = bytes.len();
        black_box(bytes);
    }
    let elapsed = started.elapsed();
    Measurement {
        avg_ns: elapsed.as_nanos() as f64 / iterations as f64,
        payload_bytes,
        allocated_bytes_per_mutation: (allocated_bytes / iterations as u128) as usize,
    }
}

fn print_comparison(name: &str, measurement: &Measurement, baseline: Option<&Measurement>) {
    let speedup = baseline.map_or(1.0, |baseline| baseline.avg_ns / measurement.avg_ns);
    let payload_reduction = baseline.map_or(1.0, |baseline| {
        baseline.payload_bytes as f64 / measurement.payload_bytes.max(1) as f64
    });
    let allocation_reduction = baseline.map_or(1.0, |baseline| {
        baseline.allocated_bytes_per_mutation as f64
            / measurement.allocated_bytes_per_mutation.max(1) as f64
    });
    println!(
        "{name}: avg_ns={:.1} payload_bytes={} allocated_bytes_per_mutation={} speedup={:.1}x payload_reduction={:.1}x allocation_reduction={:.1}x",
        measurement.avg_ns,
        measurement.payload_bytes,
        measurement.allocated_bytes_per_mutation,
        speedup,
        payload_reduction,
        allocation_reduction
    );
}

fn main() {
    let sessions: usize = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(128);
    let panes_per_session: usize = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(8);
    let iterations: usize = std::env::args()
        .nth(3)
        .and_then(|value| value.parse().ok())
        .unwrap_or(500);
    let fleet = bench_fleet(sessions, panes_per_session);
    println!(
        "workload: sessions={sessions} panes_per_session={panes_per_session} iterations={iterations}"
    );

    let fleet_json = measure(iterations, || serde_json::to_vec_pretty(&fleet).unwrap());
    print_comparison("fleet_json_pretty_per_mutation", &fleet_json, None);

    let fleet_bincode = measure(iterations, || bincode::serialize(&fleet).unwrap());
    print_comparison(
        "fleet_bincode_per_mutation",
        &fleet_bincode,
        Some(&fleet_json),
    );

    let dirty_session = measure(iterations, || {
        bincode::serialize(&fleet.sessions[0]).unwrap()
    });
    print_comparison(
        "dirty_session_bincode_per_mutation",
        &dirty_session,
        Some(&fleet_json),
    );
}

use hl_mux::model::{PaneActivity, PaneId, PaneInfo, PaneStatus, SessionId, WindowId};
use hl_mux::wire::{PaneListResult, Response};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region};
use std::hint::black_box;
use std::str::FromStr;
use std::time::Instant;

#[global_allocator]
static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> = &INSTRUMENTED_SYSTEM;

fn pane(index: usize) -> PaneInfo {
    PaneInfo {
        id: PaneId::from_str(&format!("pane:{index:032x}")).unwrap(),
        session: SessionId::from_str("session:00000000-0000-0000-0000-000000000000").unwrap(),
        window: Some(WindowId::from_str("window:00000000-0000-0000-0000-000000000000").unwrap()),
        label: Some(format!("worker-{index}")),
        status: PaneStatus::Running,
        rows: 24,
        cols: 80,
        output_bytes: 8192 + index as u64,
        pid: Some(1000 + index as u32),
        cwd: Some("/home/example/project/crates/hyperlattice".into()),
        command: vec![
            "/bin/bash".into(),
            "-lc".into(),
            "hyperlattice exec --project hyperlattice --model fast".into(),
        ],
        title: Some(format!("worker {index} — running tests")),
        input_locked: false,
        output_subscribers: 0,
        agent_name: None,
        activity: PaneActivity::Unknown,
        program_records: Vec::new(),
    }
}

fn encode_timed(response: &Response, iterations: usize) -> (f64, usize, usize) {
    let mut elapsed = 0;
    let mut allocated = 0;
    let mut bytes = 0;
    for _ in 0..iterations {
        let region = Region::new(GLOBAL);
        let start = Instant::now();
        let encoded = serde_json::to_vec(black_box(response)).unwrap();
        elapsed += start.elapsed().as_nanos();
        let stats = region.change();
        allocated += stats.bytes_allocated;
        bytes = encoded.len();
        black_box(encoded);
    }
    (
        elapsed as f64 / iterations as f64,
        allocated / iterations,
        bytes,
    )
}

fn main() {
    const PANES: usize = 64;
    const ITERATIONS: usize = 5_000;
    let panes = (0..PANES).map(pane).collect();
    let full = Response::PaneList(PaneListResult {
        revision: 42,
        unchanged: false,
        panes,
    });
    let unchanged = Response::PaneList(PaneListResult {
        revision: 42,
        unchanged: true,
        panes: Vec::new(),
    });
    let (full_ns, full_allocated, full_bytes) = encode_timed(&full, ITERATIONS);
    let (unchanged_ns, unchanged_allocated, unchanged_bytes) = encode_timed(&unchanged, ITERATIONS);
    println!(
        "conditional_pane_list: panes={PANES} full_ns={full_ns:.1} unchanged_ns={unchanged_ns:.1} speedup={:.1}x full_bytes={full_bytes} unchanged_bytes={unchanged_bytes} payload_reduction={:.1}x full_allocated_bytes={full_allocated} unchanged_allocated_bytes={unchanged_allocated} allocation_reduction={:.1}x",
        full_ns / unchanged_ns,
        full_bytes as f64 / unchanged_bytes as f64,
        full_allocated as f64 / unchanged_allocated.max(1) as f64,
    );
}

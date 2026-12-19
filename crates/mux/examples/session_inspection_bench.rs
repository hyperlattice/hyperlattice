use hl_mux::model::{
    PaneId, PaneInfo, PaneStatus, SessionId, SessionInfo, SessionInspection, WindowId, WindowInfo,
};
use hl_mux::wire::{Response, SessionInspectionResult};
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
            "hyperlattice exec --project hyperlattice".into(),
        ],
        title: Some(format!("worker {index} — running tests")),
        input_locked: false,
        output_subscribers: 0,
        agent_name: None,
        activity: hl_mux::model::PaneActivity::Unknown,
        program_records: Vec::new(),
    }
}

fn inspection() -> SessionInspection {
    let panes: Vec<_> = (0..64).map(pane).collect();
    let windows = (0..8)
        .map(|index| WindowInfo {
            id: WindowId::from_str(&format!("window:{index:032x}")).unwrap(),
            label: Some(format!("window-{index}")),
            active: index == 0,
            focused_pane: Some(panes[index * 8].id.clone()),
            panes: panes[index * 8..(index + 1) * 8]
                .iter()
                .map(|pane| pane.id.clone())
                .collect(),
        })
        .collect();
    SessionInspection {
        session: SessionInfo {
            id: SessionId::from_str("session:00000000-0000-0000-0000-000000000000").unwrap(),
            label: Some("fleet".into()),
            windows: 8,
            panes: 64,
            pane_ids: panes.iter().map(|pane| pane.id.clone()).collect(),
        },
        active_window: Some(
            WindowId::from_str("window:00000000-0000-0000-0000-000000000000").unwrap(),
        ),
        windows,
        panes,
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
        allocated += region.change().bytes_allocated;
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
    const ITERATIONS: usize = 5_000;
    let full = Response::SessionInspection(SessionInspectionResult {
        revision: 42,
        unchanged: false,
        inspection: Some(inspection()),
    });
    let unchanged = Response::SessionInspection(SessionInspectionResult {
        revision: 42,
        unchanged: true,
        inspection: None,
    });
    let (full_ns, full_allocated, full_bytes) = encode_timed(&full, ITERATIONS);
    let (unchanged_ns, unchanged_allocated, unchanged_bytes) = encode_timed(&unchanged, ITERATIONS);
    println!(
        "conditional_session_inspection: full_ns={full_ns:.1} unchanged_ns={unchanged_ns:.1} speedup={:.1}x full_bytes={full_bytes} unchanged_bytes={unchanged_bytes} payload_reduction={:.1}x full_allocated_bytes={full_allocated} unchanged_allocated_bytes={unchanged_allocated} allocation_reduction={:.1}x",
        full_ns / unchanged_ns,
        full_bytes as f64 / unchanged_bytes as f64,
        full_allocated as f64 / unchanged_allocated.max(1) as f64,
    );
}

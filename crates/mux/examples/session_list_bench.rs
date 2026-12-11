use hl_mux::model::{PaneId, SessionId, SessionInfo};
use hl_mux::wire::{Response, SessionListResult};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region};
use std::hint::black_box;
use std::str::FromStr;
use std::time::Instant;

#[global_allocator]
static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> = &INSTRUMENTED_SYSTEM;

fn session(index: usize) -> SessionInfo {
    SessionInfo {
        id: SessionId::from_str(&format!("session:{index:032x}")).unwrap(),
        label: Some(format!("build-session-{index}")),
        windows: 4,
        panes: 16,
        pane_ids: (0..16)
            .map(|pane| PaneId::from_str(&format!("pane:{index:016x}{pane:016x}")).unwrap())
            .collect(),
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
    const SESSIONS: usize = 256;
    const ITERATIONS: usize = 5_000;
    let full = Response::SessionList(SessionListResult {
        revision: 42,
        unchanged: false,
        sessions: (0..SESSIONS).map(session).collect(),
    });
    let unchanged = Response::SessionList(SessionListResult {
        revision: 42,
        unchanged: true,
        sessions: Vec::new(),
    });
    let (full_ns, full_allocated, full_bytes) = encode_timed(&full, ITERATIONS);
    let (unchanged_ns, unchanged_allocated, unchanged_bytes) = encode_timed(&unchanged, ITERATIONS);
    println!(
        "conditional_session_list: sessions={SESSIONS} full_ns={full_ns:.1} unchanged_ns={unchanged_ns:.1} speedup={:.1}x full_bytes={full_bytes} unchanged_bytes={unchanged_bytes} payload_reduction={:.1}x full_allocated_bytes={full_allocated} unchanged_allocated_bytes={unchanged_allocated} allocation_reduction={:.1}x",
        full_ns / unchanged_ns,
        full_bytes as f64 / unchanged_bytes as f64,
        full_allocated as f64 / unchanged_allocated.max(1) as f64,
    );
}

use hl_mux::wire::{AutomationInfo, AutomationListResult, Response};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region};
use std::hint::black_box;
use std::time::Instant;
#[global_allocator]
static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> = &INSTRUMENTED_SYSTEM;
fn encode_timed(response: &Response, iterations: usize) -> (f64, usize, usize) {
    let (mut elapsed, mut allocated, mut bytes) = (0, 0, 0);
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
    const ITERATIONS: usize = 2_000;
    let automations = (0..1024)
        .map(|index| AutomationInfo {
            id: format!("automation:{index:032x}"),
            name: format!("worker-status-{index}"),
            event: "pane_status_changed".into(),
            session: Some(format!("session:{index:032x}")),
            once: false,
            command: vec![
                "hyperlattice".into(),
                "exec".into(),
                "--project".into(),
                "hyperlattice".into(),
                "cargo test".into(),
            ],
            runs: index as u64,
            last_exit_status: Some(0),
            last_error: None,
        })
        .collect();
    let full = Response::AutomationList(AutomationListResult {
        revision: 42,
        unchanged: false,
        automations,
    });
    let unchanged = Response::AutomationList(AutomationListResult {
        revision: 42,
        unchanged: true,
        automations: Vec::new(),
    });
    let (full_ns, full_allocated, full_bytes) = encode_timed(&full, ITERATIONS);
    let (unchanged_ns, unchanged_allocated, unchanged_bytes) = encode_timed(&unchanged, ITERATIONS);
    println!(
        "conditional_automation_list: full_ns={full_ns:.1} unchanged_ns={unchanged_ns:.1} speedup={:.1}x full_bytes={full_bytes} unchanged_bytes={unchanged_bytes} payload_reduction={:.1}x full_allocated_bytes={full_allocated} unchanged_allocated_bytes={unchanged_allocated} allocation_reduction={:.1}x",
        full_ns / unchanged_ns,
        full_bytes as f64 / unchanged_bytes as f64,
        full_allocated as f64 / unchanged_allocated.max(1) as f64,
    );
}

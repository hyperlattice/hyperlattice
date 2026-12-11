use hl_mux::model::{PaneId, WindowId, WindowInfo};
use hl_mux::wire::{Response, WindowListResult};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region};
use std::hint::black_box;
use std::str::FromStr;
use std::time::Instant;

#[global_allocator]
static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> = &INSTRUMENTED_SYSTEM;

fn window(index: usize) -> WindowInfo {
    WindowInfo {
        id: WindowId::from_str(&format!("window:{index:032x}")).unwrap(),
        label: Some(format!("build-window-{index}")),
        active: index == 0,
        focused_pane: Some(PaneId::from_str(&format!("pane:{index:032x}")).unwrap()),
        panes: (0..4)
            .map(|pane| PaneId::from_str(&format!("pane:{index:028x}{pane:04x}")).unwrap())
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
    const WINDOWS: usize = 128;
    const ITERATIONS: usize = 5_000;
    let full = Response::WindowList(WindowListResult {
        revision: 42,
        unchanged: false,
        windows: (0..WINDOWS).map(window).collect(),
    });
    let unchanged = Response::WindowList(WindowListResult {
        revision: 42,
        unchanged: true,
        windows: Vec::new(),
    });
    let (full_ns, full_allocated, full_bytes) = encode_timed(&full, ITERATIONS);
    let (unchanged_ns, unchanged_allocated, unchanged_bytes) = encode_timed(&unchanged, ITERATIONS);
    println!(
        "conditional_window_list: windows={WINDOWS} full_ns={full_ns:.1} unchanged_ns={unchanged_ns:.1} speedup={:.1}x full_bytes={full_bytes} unchanged_bytes={unchanged_bytes} payload_reduction={:.1}x full_allocated_bytes={full_allocated} unchanged_allocated_bytes={unchanged_allocated} allocation_reduction={:.1}x",
        full_ns / unchanged_ns,
        full_bytes as f64 / unchanged_bytes as f64,
        full_allocated as f64 / unchanged_allocated.max(1) as f64,
    );
}

use base64::Engine as _;
use hl_mux::wire::{ClipboardContents, ClipboardResult, MAX_CLIPBOARD_BYTES, Response};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region};
use std::hint::black_box;
use std::time::Instant;

#[global_allocator]
static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> = &INSTRUMENTED_SYSTEM;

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
    const ITERATIONS: usize = 100;
    let bytes = vec![b'x'; MAX_CLIPBOARD_BYTES];
    let full = Response::ClipboardPoll(ClipboardResult {
        revision: 42,
        unchanged: false,
        contents: Some(ClipboardContents {
            selection: "c".into(),
            bytes_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
            byte_len: MAX_CLIPBOARD_BYTES,
            updated_at: chrono::Utc::now(),
        }),
    });
    let unchanged = Response::ClipboardPoll(ClipboardResult {
        revision: 42,
        unchanged: true,
        contents: None,
    });
    let (full_ns, full_allocated, full_bytes) = encode_timed(&full, ITERATIONS);
    let (unchanged_ns, unchanged_allocated, unchanged_bytes) = encode_timed(&unchanged, ITERATIONS);
    println!(
        "conditional_clipboard: full_ns={full_ns:.1} unchanged_ns={unchanged_ns:.1} speedup={:.1}x full_bytes={full_bytes} unchanged_bytes={unchanged_bytes} payload_reduction={:.1}x full_allocated_bytes={full_allocated} unchanged_allocated_bytes={unchanged_allocated} allocation_reduction={:.1}x",
        full_ns / unchanged_ns,
        full_bytes as f64 / unchanged_bytes as f64,
        full_allocated as f64 / unchanged_allocated.max(1) as f64,
    );
}

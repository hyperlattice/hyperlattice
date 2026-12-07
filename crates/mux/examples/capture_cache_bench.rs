use base64::Engine as _;
use hl_mux::render::{capture_html, capture_text};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region};
use std::hint::black_box;
use std::time::Instant;

#[global_allocator]
static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> = &INSTRUMENTED_SYSTEM;

fn parser(cols: u16, rows: u16) -> vt100::Parser {
    let mut parser = vt100::Parser::new(rows, cols, rows as usize);
    for row in 0..rows {
        for col in 0..cols {
            let byte = b'a' + ((row + col) % 26) as u8;
            parser.process(&[byte]);
        }
        if row + 1 < rows {
            parser.process(b"\r\n");
        }
    }
    parser
}

fn measure(label: &str, iterations: usize, mut render: impl FnMut() -> String) {
    let encoded: std::sync::Arc<str> = render().into();
    let region = Region::new(GLOBAL);
    let started = Instant::now();
    for _ in 0..iterations {
        black_box(render());
    }
    let elapsed = started.elapsed().as_nanos() as f64 / iterations as f64;
    let stats = region.change();
    let render_allocated = stats.bytes_allocated / iterations;

    let region = Region::new(GLOBAL);
    let started = Instant::now();
    for _ in 0..iterations {
        black_box(encoded.clone());
    }
    let cached_elapsed = started.elapsed().as_nanos() as f64 / iterations as f64;
    let stats = region.change();
    let cached_allocated = stats.bytes_allocated / iterations;

    println!(
        "{label}: render_avg_ns={elapsed:.1} cached_avg_ns={cached_elapsed:.1} speedup={:.1}x render_allocated_bytes={render_allocated} cached_allocated_bytes={cached_allocated} allocation_reduction={:.1}x",
        elapsed / cached_elapsed,
        render_allocated as f64 / cached_allocated.max(1) as f64
    );
}

fn main() {
    let iterations = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(500);
    let parser = parser(160, 48);
    let screen = parser.screen();
    measure("text_capture", iterations, || {
        base64::engine::general_purpose::STANDARD.encode(capture_text(screen, false, false))
    });
    measure("html_capture", iterations, || {
        base64::engine::general_purpose::STANDARD.encode(capture_html(screen, false, false))
    });

    let payload: std::sync::Arc<str> = base64::engine::general_purpose::STANDARD
        .encode(capture_text(screen, false, false))
        .into();
    let full = hl_mux::wire::CaptureResult {
        pane: hl_mux::model::PaneId::new(),
        bytes_base64: payload,
        status: hl_mux::model::PaneStatus::Running,
        capture_token: hl_mux::wire::CaptureToken::new(1, 7, 0),
        unchanged: false,
    };
    let mut unchanged = full.clone();
    unchanged.bytes_base64 = "".into();
    unchanged.capture_token = hl_mux::wire::CaptureToken::default();
    unchanged.unchanged = true;
    let full_len = serde_json::to_vec(&full).unwrap().len();
    let unchanged_len = serde_json::to_vec(&unchanged).unwrap().len();
    println!(
        "conditional_capture: full_response_bytes={full_len} unchanged_response_bytes={unchanged_len} payload_reduction={:.1}x",
        full_len as f64 / unchanged_len as f64
    );
}

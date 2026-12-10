use hl_mux::render::{pane_rows, pane_rows_reusing};
use std::hint::black_box;
use std::time::Instant;

fn main() {
    let mut parser = vt100::Parser::new(48, 160, 0);
    for row in 0..48 {
        parser
            .process(format!("\x1b[{};1H\x1b[38;5;{}m{:0150}", row + 1, row % 255, "x").as_bytes());
    }
    let iterations = 2_000;
    let start = Instant::now();
    for _ in 0..iterations {
        black_box(pane_rows(black_box(parser.screen()), 160, 48));
    }
    let full_ns = start.elapsed().as_nanos() as f64 / iterations as f64;
    let previous = pane_rows(parser.screen(), 160, 48);
    let mut scratch = Vec::new();
    let start = Instant::now();
    for _ in 0..iterations {
        black_box(pane_rows_reusing(
            black_box(parser.screen()),
            160,
            48,
            black_box(&mut scratch),
            black_box(&previous),
        ));
    }
    let reuse_ns = start.elapsed().as_nanos() as f64 / iterations as f64;
    let full_bytes: usize = previous.iter().map(|row| row.len()).sum();
    let row_bytes = previous[0].len();
    println!(
        "row_format_reuse: full_ns={full_ns:.1} reuse_ns={reuse_ns:.1} speedup={:.1}x full_row_bytes={full_bytes} single_row_bytes={row_bytes} logical_copy_reduction={:.1}x",
        full_ns / reuse_ns,
        full_bytes as f64 / row_bytes as f64,
    );
}

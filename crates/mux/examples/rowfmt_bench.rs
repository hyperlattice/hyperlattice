use std::hint::black_box;
use std::time::Instant;

fn main() {
    let iterations = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(20_000usize);
    let mut parser = vt100::Parser::new(30, 100, 2_000);
    let line = (0..100)
        .map(|index| b'a' + (index % 26) as u8)
        .collect::<Vec<_>>();
    assert_eq!(line.len(), 100);
    for row in 0..30 {
        parser.process(&line);
        if row + 1 != 30 {
            parser.process(b"\r\n");
        }
    }
    let start = Instant::now();
    let mut bytes = 0usize;
    for _ in 0..iterations {
        for row in parser.screen().rows_formatted(0, 100).take(30) {
            bytes = bytes.wrapping_add(black_box(row).len());
        }
    }
    let elapsed = start.elapsed();
    println!(
        "iterations={iterations} bytes={bytes} total_ms={:.3} rows_per_sec={:.0} ns_per_row={:.1}",
        elapsed.as_secs_f64() * 1000.0,
        iterations as f64 * 30.0 / elapsed.as_secs_f64(),
        elapsed.as_nanos() as f64 / (iterations as f64 * 30.0),
    );
}

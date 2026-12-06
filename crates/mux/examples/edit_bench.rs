use std::hint::black_box;
use std::time::Instant;

fn main() {
    let iterations: usize = std::env::args()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(10_000);
    let cols: usize = std::env::args()
        .nth(2)
        .and_then(|v| v.parse().ok())
        .unwrap_or(120);
    let mut parser = vt100::Parser::new(1, cols as u16, 0);
    let fill = vec![b'x'; cols];
    parser.process(&fill);
    let command = b"\x1b[1;2H\x1b[@\x1b[P";
    let started = Instant::now();
    for _ in 0..iterations {
        parser.process(command);
        black_box(parser.screen());
    }
    let elapsed = started.elapsed();
    println!(
        "iterations={iterations} cols={cols} total_ms={:.3} avg_ns={:.1}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_nanos() as f64 / iterations as f64
    );
}

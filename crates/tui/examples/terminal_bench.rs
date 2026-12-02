use std::time::Instant;

fn main() {
    let iterations = std::env::args()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(10);
    let line = b"hello terminal output line with enough printable text to measure throughput\n";
    let mut data = Vec::new();
    while data.len() < 1024 * 1024 {
        data.extend_from_slice(line);
    }
    let mut total = 0.0;
    for _ in 0..iterations {
        let mut parser = vt100::Parser::new(30, 120, 2000);
        let start = Instant::now();
        parser.process(&data);
        let elapsed = start.elapsed().as_secs_f64();
        total += elapsed;
    }
    println!(
        "terminal_bytes={} iterations={iterations} total_ms={:.3} avg_MBps={:.1}",
        data.len(),
        total * 1000.0,
        data.len() as f64 / (total / iterations as f64) / 1_000_000.0
    );
}

use std::time::Instant;

fn main() {
    let bytes = std::env::args()
        .nth(1)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(8 * 1024 * 1024);
    let mode = std::env::args().nth(2).unwrap_or_else(|| "lines".into());
    let unit: &[u8] = if mode == "lines" { b"x\r\n" } else { b"xx" };
    let chunk = unit.repeat(4096);
    let mut parser = vt100::Parser::new(24, 80, 0);
    let started = Instant::now();
    let mut remaining = bytes;
    while remaining > 0 {
        let len = remaining.min(chunk.len());
        parser.process(&chunk[..len]);
        remaining -= len;
    }
    let elapsed = started.elapsed();
    println!(
        "bytes={bytes} mode={mode} elapsed={elapsed:?} throughput={:.1}MiB/s",
        bytes as f64 / 1024.0 / 1024.0 / elapsed.as_secs_f64()
    );
}

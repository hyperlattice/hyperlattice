use std::hint::black_box;
use std::time::Instant;

fn main() {
    let rows = std::env::args()
        .nth(1)
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(24);
    let cols = std::env::args()
        .nth(2)
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(80);
    let mib = std::env::args()
        .nth(3)
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(32);
    let scrollback = std::env::args()
        .nth(4)
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    let varied = std::env::args()
        .nth(5)
        .is_some_and(|value| value == "varied");
    let bytes: Vec<u8> = if varied {
        (0..mib * 1024 * 1024)
            .map(|index| b'a' + (index % 23) as u8)
            .collect()
    } else {
        vec![b'x'; mib * 1024 * 1024]
    };
    let started = Instant::now();
    let mut parser = vt100::Parser::new(rows, cols, scrollback);
    for chunk in bytes.chunks(1024) {
        parser.process(chunk);
    }
    black_box(parser.screen().contents());
    let elapsed = started.elapsed();
    println!(
        "bytes={} wall={:?} throughput={:.1}MB/s",
        bytes.len(),
        elapsed,
        bytes.len() as f64 / elapsed.as_secs_f64() / 1e6
    );
}

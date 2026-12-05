use std::hint::black_box;
use std::time::Instant;

fn main() {
    let lines: usize = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(20_000);
    let cols: u16 = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(120);
    let scrollback: usize = std::env::args()
        .nth(3)
        .and_then(|value| value.parse().ok())
        .unwrap_or(16_384);
    let colored = std::env::args()
        .nth(4)
        .is_some_and(|value| value == "colored");
    let mut parser = vt100::Parser::new(24, cols, scrollback);
    let started = Instant::now();
    let mut bytes = 0usize;
    for chunk in 0..lines.div_ceil(1024) {
        let mut input = Vec::new();
        for index in chunk * 1024..((chunk + 1) * 1024).min(lines) {
            if colored {
                input.extend_from_slice(
                    format!(
                        "\x1b[32mok\x1b[0m line {index}: ordinary build output with enough text\r\n"
                    )
                    .as_bytes(),
                );
            } else {
                input.extend_from_slice(
                    format!("line {index}: ordinary build output with enough text\r\n").as_bytes(),
                );
            }
        }
        bytes += input.len();
        parser.process(&input);
    }
    let elapsed = started.elapsed();
    black_box(&parser);
    println!(
        "lines={lines} cols={cols} scrollback={scrollback} bytes={bytes} elapsed_ms={:.3} mbps={:.1}",
        elapsed.as_secs_f64() * 1000.0,
        bytes as f64 / elapsed.as_secs_f64() / 1_000_000.0
    );
}

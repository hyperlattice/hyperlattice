use std::hint::black_box;
use std::time::Instant;

fn measure(label: &str, bytes: &[u8], scrollback: usize) {
    let mut parser = vt100::Parser::new(24, 80, scrollback);
    parser.process(&bytes[..bytes.len().min(4096)]);
    let started = Instant::now();
    parser.process(black_box(bytes));
    let elapsed = started.elapsed();
    let mbps = bytes.len() as f64 / elapsed.as_secs_f64() / 1_000_000.0;
    println!(
        "{label} scrollback={scrollback} bytes={} elapsed_ms={:.3} mbps={:.1}",
        bytes.len(),
        elapsed.as_secs_f64() * 1000.0,
        mbps
    );
}

fn main() {
    let mut plain = Vec::new();
    for index in 0..20_000 {
        plain.extend_from_slice(
            format!("line {index}: ordinary build output with a few words\r\n").as_bytes(),
        );
    }
    let mut colored = Vec::new();
    for index in 0..20_000 {
        colored.extend_from_slice(
            format!("\x1b[32mok\x1b[0m line {index}: colored build output\r\n").as_bytes(),
        );
    }
    let mut stream = vec![b'x'; 1_000_000];
    stream.extend_from_slice(&vec![b'x'; 1_000_000]);
    let mut control = Vec::new();
    for index in 0..20_000 {
        control.extend_from_slice(format!("\x1b[2K\rprogress {index}\x1b[1A\x1b[1B").as_bytes());
    }
    let filter = std::env::args().nth(1);
    for (label, bytes) in [
        ("plain", plain),
        ("stream", stream),
        ("colored", colored),
        ("control", control),
    ] {
        if filter.as_deref().is_some_and(|filter| filter != label) {
            continue;
        }
        for scrollback in [2000, 200, 50, 0] {
            measure(label, &bytes, scrollback);
        }
    }
}

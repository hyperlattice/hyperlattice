use std::hint::black_box;
use std::time::{Duration, Instant};

use base64::Engine;
use bytes::Bytes;

fn paste_payload(encoded: &str, selection: u8) -> Vec<u8> {
    let mut payload = Vec::with_capacity(encoded.len() + 8);
    payload.extend_from_slice(b"\x1b]52;");
    payload.push(selection);
    payload.push(b';');
    payload.extend_from_slice(encoded.as_bytes());
    payload.push(b'\x07');
    payload
}

fn main() {
    let decoded_bytes = 768 * 1024usize;
    let pastes = 128usize;
    let rounds = 30usize;
    let decoded = vec![b'x'; decoded_bytes];
    let encoded = base64::engine::general_purpose::STANDARD.encode(&decoded);

    let mut baseline_time = Duration::MAX;
    let mut baseline_checksum = 0usize;
    for _ in 0..rounds {
        let begin = Instant::now();
        for _ in 0..pastes {
            let encoded = base64::engine::general_purpose::STANDARD.encode(&decoded);
            let payload = paste_payload(&encoded, b'c');
            baseline_checksum += payload.len();
            black_box(payload);
        }
        baseline_time = baseline_time.min(begin.elapsed());
    }
    black_box(baseline_checksum);

    let cached = Bytes::from(paste_payload(&encoded, b'c'));
    let mut cached_time = Duration::MAX;
    let mut cached_checksum = 0usize;
    for _ in 0..rounds {
        let begin = Instant::now();
        for _ in 0..pastes {
            let payload = cached.clone();
            cached_checksum += payload.len();
            black_box(payload);
        }
        cached_time = cached_time.min(begin.elapsed());
    }
    black_box(cached_checksum);

    let baseline_memory = pastes * (encoded.len() + encoded.len() + 8);
    let cached_memory = cached.len() + pastes * std::mem::size_of::<Bytes>();
    println!(
        "decoded-bytes={decoded_bytes} pastes={pastes} rounds={rounds}\nclipboard-paste encode-per-paste={baseline_time:?} cached-payload={cached_time:?} speedup={:.1}x\npaste-memory encode-per-paste={baseline_memory}B cached-payload={cached_memory}B reduction={:.1}x",
        baseline_time.as_secs_f64() / cached_time.as_secs_f64(),
        baseline_memory as f64 / cached_memory as f64,
    );
}

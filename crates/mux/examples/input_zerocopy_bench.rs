use std::hint::black_box;
use std::time::{Duration, Instant};

use bytes::Bytes;
use hl_mux::model::PaneId;
use hl_mux::wire::{decode_input, encode_input};

fn decode_input_copy(payload: &Bytes) -> Option<(String, Vec<u8>)> {
    if payload.len() < 2 {
        return None;
    }
    let len = usize::from(u16::from_le_bytes([payload[0], payload[1]]));
    if payload.len() < 2 + len {
        return None;
    }
    let id = std::str::from_utf8(&payload[2..2 + len]).ok()?.to_owned();
    Some((id, payload[2 + len..].to_vec()))
}

fn main() {
    let rounds = 100usize;
    let input_bytes = 1024 * 1024usize;
    let pane = PaneId::new();
    let payload = encode_input(&pane, &vec![b'x'; input_bytes]);

    let mut copy_time = Duration::MAX;
    let mut copy_checksum = 0usize;
    for _ in 0..rounds {
        let begin = Instant::now();
        let (id, bytes) = decode_input_copy(&payload).unwrap();
        black_box(id.len() + bytes.len() + bytes[0] as usize);
        copy_checksum += bytes.len();
        copy_time = copy_time.min(begin.elapsed());
    }
    black_box(copy_checksum);
    let copy_memory = payload.len() + pane.as_str().len() * 2;

    let mut shared_time = Duration::MAX;
    let mut shared_checksum = 0usize;
    for _ in 0..rounds {
        let begin = Instant::now();
        let (id, bytes) = decode_input(&payload).unwrap();
        black_box(id.len() + bytes.len() + bytes[0] as usize);
        shared_checksum += bytes.len();
        shared_time = shared_time.min(begin.elapsed());
    }
    black_box(shared_checksum);
    let shared_memory = std::mem::size_of::<Bytes>();

    println!(
        "input-bytes={input_bytes} rounds={rounds}\ninput-dispatch copy={copy_time:?} zero-copy={shared_time:?} speedup={:.1}x\ninput-memory copy={copy_memory}B zero-copy={shared_memory}B reduction={:.1}x",
        copy_time.as_secs_f64() / shared_time.as_secs_f64(),
        copy_memory as f64 / shared_memory as f64,
    );
}

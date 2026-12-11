use std::hint::black_box;
use std::time::{Duration, Instant};

use bytes::Bytes;
use hl_mux::model::PaneId;
use hl_mux::wire::{
    decode_input, decode_input_v2, encode_input, encode_input_v2, output_stream_id,
};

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

    let stream = output_stream_id(pane.as_str());
    let sequenced = encode_input_v2(stream, 1, &vec![b'x'; input_bytes]);
    let mut sequenced_time = Duration::MAX;
    let mut sequenced_checksum = 0usize;
    for _ in 0..rounds {
        let begin = Instant::now();
        let (decoded_stream, sequence, bytes) = decode_input_v2(&sequenced).unwrap();
        black_box(decoded_stream + sequence + bytes.len() as u64 + u64::from(bytes[0]));
        sequenced_checksum += bytes.len();
        sequenced_time = sequenced_time.min(begin.elapsed());
    }
    black_box(sequenced_checksum);

    let repetitive = vec![b'x'; 16 * 1024];
    let compressed_repetitive = lz4_flex::block::compress_prepend_size(&repetitive);
    let legacy_large_wire = encode_input(&pane, &repetitive).len() + 5;
    let compressed_large_wire = encode_input_v2(stream, 1, &compressed_repetitive).len() + 5;

    let legacy_small = encode_input(&pane, b"x").len() + 5;
    let sequenced_small = encode_input_v2(stream, 1, b"x").len() + 5;
    println!(
        "input-bytes={input_bytes} rounds={rounds}\ninput-dispatch copy={copy_time:?} zero-copy={shared_time:?} speedup={:.1}x\ninput-memory copy={copy_memory}B zero-copy={shared_memory}B reduction={:.1}x\ninput-v2-dispatch zero-copy={sequenced_time:?}\ninput-wire small-input legacy={legacy_small}B v2={sequenced_small}B reduction={:.1}x
input-wire repetitive-16k legacy={legacy_large_wire}B lz4-v2={compressed_large_wire}B reduction={:.1}x",
        copy_time.as_secs_f64() / shared_time.as_secs_f64(),
        copy_memory as f64 / shared_memory as f64,
        legacy_small as f64 / sequenced_small as f64,
        legacy_large_wire as f64 / compressed_large_wire as f64,
    );
}

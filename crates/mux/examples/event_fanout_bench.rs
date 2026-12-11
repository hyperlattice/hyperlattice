use hl_mux::model::Event;
use hl_mux::wire::encode_event;
use std::hint::black_box;
use std::time::Instant;

fn main() {
    let subscribers = 128usize;
    let rounds = 1000usize;
    let mut event = Event::new("pane_output");
    event.data = serde_json::json!({"text": "x".repeat(4096), "sequence": 1});
    let len = encode_event(&event).unwrap().payload.len();
    let start = Instant::now();
    for _ in 0..rounds {
        let frames: Vec<_> = (0..subscribers)
            .map(|_| encode_event(black_box(&event)).unwrap())
            .collect();
        black_box(frames);
    }
    let uncached = start.elapsed() / rounds as u32;
    let start = Instant::now();
    for _ in 0..rounds {
        let shared = encode_event(black_box(&event)).unwrap();
        let frames: Vec<_> = (0..subscribers).map(|_| shared.clone()).collect();
        black_box(frames);
    }
    let cached = start.elapsed() / rounds as u32;
    let uncached_bytes = len * subscribers;
    println!(
        "subscribers={subscribers} rounds={rounds}\nevent-fanout uncached={uncached:?} shared-cache={cached:?} speedup={:.1}x\nevent-memory uncached={uncached_bytes}B shared-cache={len}B reduction={subscribers:.1}x",
        uncached.as_secs_f64() / cached.as_secs_f64()
    );
}

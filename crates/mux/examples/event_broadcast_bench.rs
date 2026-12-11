use hl_mux::model::Event;
use hl_mux::wire::encode_event;
use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

fn main() {
    let subscribers = 128usize;
    let rounds = 1000usize;
    let mut event = Event::new("pane_output");
    event.data = serde_json::json!({"text": "x".repeat(16384), "sequence": 1});
    let len = encode_event(&event).unwrap().payload.len();
    let start = Instant::now();
    for _ in 0..rounds {
        let copies: Vec<_> = (0..subscribers)
            .map(|_| black_box(&event).clone())
            .collect();
        black_box(copies);
    }
    let deep = start.elapsed() / rounds as u32;
    let shared = Arc::new(event);
    let start = Instant::now();
    for _ in 0..rounds {
        let copies: Vec<_> = (0..subscribers)
            .map(|_| Arc::clone(black_box(&shared)))
            .collect();
        black_box(copies);
    }
    let arc = start.elapsed() / rounds as u32;
    let deep_bytes = len * subscribers;
    println!(
        "subscribers={subscribers} rounds={rounds}\nevent-broadcast deep-clone={deep:?} shared-arc={arc:?} speedup={:.1}x\nevent-memory deep-clone={deep_bytes}B shared-arc={len}B reduction={subscribers:.1}x",
        deep.as_secs_f64() / arc.as_secs_f64()
    );
}

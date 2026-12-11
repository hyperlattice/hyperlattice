use hyperlattice::testing::{booted, press, render, type_text};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::Instant;

fn main() {
    let prompts = std::env::args()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    let rounds = std::env::args()
        .nth(2)
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);
    let mut samples = Vec::new();
    let mut hashes = Vec::new();
    for _ in 0..rounds {
        let mut state = booted(120, 40);
        press(&mut state, "alt+4");
        type_text(&mut state, "start the first turn");
        press(&mut state, "enter");
        let start = Instant::now();
        for index in 0..prompts {
            type_text(&mut state, &format!("/queue follow up {index}"));
            press(&mut state, "enter");
        }
        samples.push(start.elapsed().as_secs_f64() * 1000.0 / prompts as f64);
        let screen = render(&state);
        let mut hasher = DefaultHasher::new();
        screen.hash(&mut hasher);
        hashes.push(hasher.finish());
    }
    let avg = samples.iter().sum::<f64>() / samples.len() as f64;
    let spread = samples
        .iter()
        .fold(0.0f64, |spread, sample| spread.max((sample - avg).abs()));
    println!(
        "queued_prompts={prompts} rounds={rounds} avg_ms_per_prompt={avg:.4} spread_ms={spread:.4} output_hash={:x}",
        hashes[0]
    );
    assert!(hashes.iter().all(|hash| *hash == hashes[0]));
}

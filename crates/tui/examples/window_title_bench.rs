use hyperlattice::app::{AppState, window_title};
use hyperlattice::testing::{booted, press, type_text};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::hint::black_box;
use std::time::Instant;

fn measure(state: &AppState, iterations: usize) -> (f64, String, u64) {
    let title = window_title(state);
    let started = Instant::now();
    for _ in 0..iterations {
        black_box(window_title(black_box(state)));
    }
    let elapsed = started.elapsed();
    let mut hasher = DefaultHasher::new();
    title.hash(&mut hasher);
    (
        elapsed.as_nanos() as f64 / iterations as f64,
        title,
        hasher.finish(),
    )
}

fn main() {
    let iterations = std::env::args()
        .nth(1)
        .and_then(|arg| arg.parse().ok())
        .unwrap_or(100_000);
    let mut state = booted(120, 40);
    let session = state
        .model
        .sessions()
        .find(|session| session.title == "fix-auth-bug")
        .expect("fixture session")
        .id;
    state.model.active = Some(session);

    let (disabled_ns, disabled_title, _) = measure(&state, iterations);
    type_text(&mut state, "/status-title");
    press(&mut state, "enter");
    let (enabled_ns, enabled_title, output_hash) = measure(&state, iterations);

    println!(
        "window_title_iterations={iterations} disabled_avg_ns={disabled_ns:.1} enabled_avg_ns={enabled_ns:.1} enabled_len={} enabled_hash={output_hash:x} disabled={disabled_title:?} enabled={enabled_title:?}",
        enabled_title.len()
    );
}

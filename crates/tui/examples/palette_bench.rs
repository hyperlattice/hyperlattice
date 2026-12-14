#[path = "support/palette_fixture.rs"]
mod palette_fixture;

use hyperlattice::testing::{booted, press, render, type_text};
use std::time::Instant;

fn main() {
    let iterations = 20;
    let entries = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(10_000);
    let mut state = booted(120, 40);
    palette_fixture::apply(&mut state, entries);
    for query in ["", "zzz-no-match", "session", "fxlgn", "rfctr db"] {
        state.palette = Default::default();
        press(&mut state, "ctrl+p");
        if !query.is_empty() {
            type_text(&mut state, query);
        }
        let first_start = Instant::now();
        let _ = render(&state);
        let first = first_start.elapsed();
        let start = Instant::now();
        for _ in 0..iterations {
            let _ = render(&state);
        }
        let elapsed = start.elapsed();
        println!(
            "query={query:?} first_ms={:.3} warm_avg_ms={:.3}",
            first.as_secs_f64() * 1000.0,
            elapsed.as_secs_f64() * 1000.0 / (iterations as f64)
        );
    }
    state.palette = Default::default();
    press(&mut state, "ctrl+p");
    let _ = render(&state);
    press(&mut state, "esc");
    press(&mut state, "ctrl+p");
    let reopen_start = Instant::now();
    let _ = render(&state);
    println!(
        "reopen reopen_ms={:.3}",
        reopen_start.elapsed().as_secs_f64() * 1000.0
    );

    for query in ["session", "session-9999", "fxlgn", "rfctr db"] {
        let repetitions = 20;
        let mut typing = 0.0;
        let mut keystrokes = 0;
        for _ in 0..repetitions {
            state.palette = Default::default();
            press(&mut state, "ctrl+p");
            for c in query.chars() {
                type_text(&mut state, &c.to_string());
                let start = Instant::now();
                let _ = render(&state);
                typing += start.elapsed().as_secs_f64();
                keystrokes += 1;
            }
        }
        println!(
            "typing={query:?} keystrokes={keystrokes} total_ms={:.3} avg_ms={:.3}",
            typing * 1000.0,
            typing * 1000.0 / keystrokes as f64
        );
    }
}

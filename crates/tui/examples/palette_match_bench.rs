#[path = "support/palette_fixture.rs"]
mod palette_fixture;

use hyperlattice::testing::{booted, press, render, type_text};
use std::time::Instant;

const QUERIES: &[&str] = &[
    "fxlgn",
    "rfctr db",
    "qx 9",
    "prstw 12",
    "zzz-no-match",
    "résumé",
    "^fix",
    "!x y",
    "'login",
];

fn main() {
    let mut state = booted(120, 40);
    let entries = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(10_000);
    palette_fixture::apply(&mut state, entries);

    for query in QUERIES {
        state.palette = Default::default();
        press(&mut state, "ctrl+p");
        let _ = render(&state);
        type_text(&mut state, query);
        let start = Instant::now();
        let _ = render(&state);
        let first = start.elapsed();
        let last = query.chars().last().unwrap().to_string();
        let iterations = 20;
        let mut total = 0.0;
        for _ in 0..iterations {
            press(&mut state, "backspace");
            let _ = render(&state);
            type_text(&mut state, &last);
            let start = Instant::now();
            let _ = render(&state);
            total += start.elapsed().as_secs_f64();
        }
        println!(
            "query={query:?} scoring_first_ms={:.3} rescoring_avg_ms={:.3}",
            first.as_secs_f64() * 1000.0,
            total * 1000.0 / iterations as f64
        );
    }
}

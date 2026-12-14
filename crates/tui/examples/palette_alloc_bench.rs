#[path = "support/palette_fixture.rs"]
mod palette_fixture;

use hyperlattice::testing::{booted, press, render, type_text};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use std::alloc::System;

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

fn digest(text: &str) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn main() {
    let mut state = booted(120, 40);
    let entries = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(10_000);
    palette_fixture::apply(&mut state, entries);
    for query in [
        "",
        "fxlgn",
        "rfctr db",
        "qx 9",
        "prstw 12",
        "zzz-no-match",
        "résumé",
        "^fix",
        "!x y",
        "'login",
    ] {
        state.palette = Default::default();
        press(&mut state, "ctrl+p");
        if !query.is_empty() {
            type_text(&mut state, query);
        }
        let region = Region::new(GLOBAL);
        let screen = render(&state);
        let stats = region.change();
        println!(
            "query={query:?} len={} digest={:016x} allocations={} reallocations={}",
            screen.len(),
            digest(&screen),
            stats.allocations,
            stats.reallocations
        );
    }
}

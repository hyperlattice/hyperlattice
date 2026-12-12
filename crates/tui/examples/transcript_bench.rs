use hl_core::{AgentEvent, EngineEvent, StopReason};
use hyperlattice::testing::{booted, render};
use std::time::Instant;

fn varied_markdown(markdown: &str, index: usize) -> String {
    markdown.replace("fn summarize", &format!("fn summarize_{index}"))
}

fn repeated_markdown(markdown: &str, count: usize, base: usize) -> String {
    (0..count)
        .map(|index| varied_markdown(markdown, base + index))
        .collect()
}

fn make_state(markdown: &str, repeats: usize, salt: usize) -> hyperlattice::app::AppState {
    let mut state = booted(120, 40);
    let session = state
        .model
        .sessions()
        .find(|session| session.title == "tui-plan")
        .expect("fixture session")
        .id;
    state.model.active = Some(session);
    // Start with an empty session so history reconciliation installs the fixture.
    state.model.transcripts.remove(&session);
    let mut events = Vec::new();
    for _ in 0..repeats {
        events.push(AgentEvent::UserMessage(
            "render the benchmark transcript".into(),
        ));
        events.push(AgentEvent::TextDelta(format!(
            "# benchmark turn {}\n\n{}",
            events.len(),
            repeated_markdown(markdown, 12, salt * 1000 + events.len() * 12)
        )));
        events.push(AgentEvent::TurnEnded(StopReason::EndTurn));
    }
    state.model.apply(EngineEvent::History {
        session,
        events,
        complete: true,
        base_seq: 0,
        next_seq: 0,
        cursor_hash: 0,
        reset: true,
        speculative_tail: false,
        has_more: false,
    });
    assert!(!state.model.transcripts[&session].items.is_empty() || repeats == 0);
    state
}

fn main() {
    let iterations = std::env::args()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(100);
    let repeats = std::env::args()
        .nth(2)
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);
    let mode = std::env::args().nth(3).unwrap_or_default();
    let fixture = include_str!("transcript_bench_fixture.md");
    let owned;
    let markdown = match mode.as_str() {
        "plaincode" => {
            owned = fixture.replace("```rust", "```zzzz");
            owned.as_str()
        }
        _ => fixture,
    };
    let cold_iterations = iterations.min(30);
    let cold_start = Instant::now();
    for index in 0..cold_iterations {
        let state = make_state(markdown, repeats, index + 1);
        let _ = render(&state);
    }
    let cold = cold_start.elapsed();
    let state = make_state(markdown, repeats, 0);
    for _ in 0..5 {
        let _ = render(&state);
    }
    let start = Instant::now();
    for _ in 0..iterations {
        let _ = render(&state);
    }
    let elapsed = start.elapsed();
    println!(
        "transcript_bytes={} iterations={iterations} cold_avg_ms={:.3} warm_avg_ms={:.3}",
        repeated_markdown(markdown, 12, 0).len() * repeats,
        cold.as_secs_f64() * 1000.0 / cold_iterations as f64,
        elapsed.as_secs_f64() * 1000.0 / iterations as f64
    );
}

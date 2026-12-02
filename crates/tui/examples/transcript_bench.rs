use hl_core::{AgentEvent, EngineEvent, StopReason};
use hyperlattice::testing::{booted, render};
use std::time::Instant;

fn make_state(markdown: &str, repeats: usize) -> hyperlattice::app::AppState {
    let mut state = booted(120, 40);
    let session = state
        .model
        .sessions
        .iter()
        .find(|session| session.title == "tui-plan")
        .expect("fixture session")
        .id;
    state.model.active = Some(session);
    let mut events = Vec::new();
    for _ in 0..repeats {
        events.push(AgentEvent::UserMessage(
            "render the benchmark transcript".into(),
        ));
        events.push(AgentEvent::TextDelta(format!(
            "# benchmark turn {}\n\n{}",
            events.len(),
            markdown.repeat(12)
        )));
        events.push(AgentEvent::TurnEnded(StopReason::EndTurn));
    }
    state.model.apply(EngineEvent::History { session, events });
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
    let markdown = include_str!("transcript_bench_fixture.md");
    let cold_iterations = iterations.min(30);
    let cold_start = Instant::now();
    for _ in 0..cold_iterations {
        let state = make_state(markdown, repeats);
        let _ = render(&state);
    }
    let cold = cold_start.elapsed();
    let state = make_state(markdown, repeats);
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
        markdown.len() * 12 * repeats,
        cold.as_secs_f64() * 1000.0 / cold_iterations as f64,
        elapsed.as_secs_f64() * 1000.0 / iterations as f64
    );
}

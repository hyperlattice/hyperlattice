use hl_core::AgentEvent;
use hyperlattice::app::view;
use hyperlattice::testing::{booted, render};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use std::time::Instant;

fn main() {
    let iterations = std::env::args()
        .nth(1)
        .and_then(|arg| arg.parse().ok())
        .unwrap_or(25);
    let mut state = booted(120, 40);
    let session = state.model.active.expect("fixture has an active session");
    let transcript = state.model.transcripts.entry(session).or_default();
    for index in 0..80 {
        transcript.apply_owned(AgentEvent::UserMessage(format!(
            "Implement subsystem {index} and explain the tradeoffs."
        )));
        transcript.apply_owned(AgentEvent::TextDelta(format!(
            "## Subsystem {index}\n\nUse a small immutable state update. \\(x^2 + y^2\\) stays inline.\n\n```rust\nfn update(state: &mut State, event: Event) -> Vec<Effect> {{\n    let started = Instant::now();\n    state.apply(event);\n    vec![Effect::Refresh {{ elapsed: started.elapsed() }}]\n}}\n```\n\n```mermaid\nflowchart LR\n    input --> update --> render --> terminal\n```\n\n- keep the hot path allocation-free\n- cache work that does not change\n- measure before and after\n\n"
        )));
    }
    let _ = render(&state);
    let started = Instant::now();
    for _ in 0..iterations {
        let _ = render(&state);
    }
    let elapsed = started.elapsed();
    println!(
        "screen_iterations={iterations} total_ms={:.3} avg_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1000.0 / f64::from(iterations)
    );

    let started = Instant::now();
    for index in 0..iterations {
        state
            .model
            .transcripts
            .entry(session)
            .or_default()
            .apply_owned(AgentEvent::TextDelta(format!(" streamed-{index}")));
        let _ = render(&state);
    }
    let elapsed = started.elapsed();
    println!(
        "stream_iterations={iterations} total_ms={:.3} avg_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1000.0 / f64::from(iterations)
    );

    let mut terminal = Terminal::new(TestBackend::new(120, 40)).expect("test backend");
    terminal
        .draw(|frame| view(&state, frame))
        .expect("prime draw");
    let started = Instant::now();
    for _ in 0..iterations {
        terminal.draw(|frame| view(&state, frame)).expect("draw");
    }
    let elapsed = started.elapsed();
    println!(
        "draw_iterations={iterations} total_ms={:.3} avg_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1000.0 / f64::from(iterations)
    );
}

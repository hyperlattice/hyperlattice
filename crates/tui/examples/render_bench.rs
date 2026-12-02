use hl_core::AgentEvent;
use hyperlattice::app::view;
use hyperlattice::testing::booted;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use std::time::Instant;

fn main() {
    let (width, height) = (120, 40);
    let iterations = std::env::args()
        .nth(1)
        .and_then(|arg| arg.parse::<usize>().ok())
        .unwrap_or(50);
    let mut state = booted(width, height);
    let session = state.model.sessions[0].id;
    state.model.active = Some(session);
    for index in 0..120 {
        let transcript = state.model.transcripts.entry(session).or_default();
        transcript.apply(&AgentEvent::UserMessage(format!("Implement step {index}")));
        transcript.apply(&AgentEvent::TextDelta(format!(
            "## Result {index}\n\nThe implementation uses **incremental rendering** and keeps `O(n)` scanning bounded.\n\n```rust\nfn render_step_{index}(input: &str) -> String {{\n    input.lines().filter_map(|line| line.strip_prefix(\"+\")).collect()\n}}\n```\n\n- validates edge cases\n- avoids repeated allocation\n- preserves ordering\n"
        )));
    }
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
    terminal
        .draw(|frame| view(&state, frame))
        .expect("warmup draw");
    let start = Instant::now();
    for _ in 0..iterations {
        terminal
            .draw(|frame| view(&state, frame))
            .expect("bench draw");
    }
    let elapsed = start.elapsed();
    println!(
        "{iterations} frames in {elapsed:?}: {:.3} ms/frame",
        elapsed.as_secs_f64() * 1000.0 / iterations as f64
    );
}

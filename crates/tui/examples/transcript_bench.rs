use hl_core::AgentEvent;
use hyperlattice::testing::{booted, empty, render};
use hyperlattice::transcript::Transcript;
use std::time::Instant;

fn rich_markdown() -> String {
    let mut text = String::new();
    for index in 0..18 {
        text.push_str(&format!(
            "## Section {index}\n\nInline math: $\\alpha_i^2$, $e^{{-x}}$ and $x \\in \\mathbb{{R}}$.\n\n$$\\sigma = \\sqrt{{\\frac{{1}}{{N}} \\sum_{{i=1}}^{{N}} (x_i - \\mu)^2}}$$\n\n```rust\nfn section_{index}() {{\n    let values = (0..120).map(|index| index * 2).collect::<Vec<_>>();\n    println!(\"{{values:?}}\");\n}}\n```\n\n```mermaid\nflowchart LR\n    A[Input] --> B[Model]\n    B --> C[Output]\n```\n\n"
        ));
    }
    text
}

fn measure(label: &str, state: &hyperlattice::app::AppState, iterations: u32) {
    for _ in 0..2 {
        let _ = render(state);
    }
    let start = Instant::now();
    for _ in 0..iterations {
        let _ = render(state);
    }
    let elapsed = start.elapsed();
    println!(
        "{label} iterations={iterations} total_ms={:.3} avg_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1000.0 / f64::from(iterations)
    );
}

fn measure_persistent(label: &str, state: &hyperlattice::app::AppState, iterations: u32) {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    for _ in 0..2 {
        terminal
            .draw(|frame| hyperlattice::app::view(state, frame))
            .unwrap();
    }
    let start = Instant::now();
    for _ in 0..iterations {
        terminal
            .draw(|frame| hyperlattice::app::view(state, frame))
            .unwrap();
    }
    let elapsed = start.elapsed();
    println!(
        "{label}_persistent iterations={iterations} total_ms={:.3} avg_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1000.0 / f64::from(iterations)
    );
}

fn main() {
    let iterations = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(20);
    let mut state = booted(120, 40);
    state.model.active = state
        .model
        .sessions
        .iter()
        .find(|session| session.title == "tui-plan")
        .map(|session| session.id);
    let active = state.model.active.expect("tui-plan exists");
    let mut transcript = Transcript::default();
    let markdown = rich_markdown();
    transcript.apply(&AgentEvent::UserMessage("render a rich transcript".into()));
    transcript.apply(&AgentEvent::TextDelta(markdown.clone()));
    state.model.transcripts.insert(active, transcript);
    println!("rich_transcript_bytes={}", markdown.len());
    measure("rich_transcript", &state, iterations);
    measure_persistent("rich_transcript", &state, iterations);
    let fixture = booted(120, 40);
    measure("fixture_transcript", &fixture, iterations);
    measure_persistent("fixture_transcript", &fixture, iterations);
    let empty = empty(120, 40);
    measure("empty_shell", &empty, iterations);
    measure_persistent("empty_shell", &empty, iterations);
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    for _ in 0..2 {
        terminal.draw(|_| {}).unwrap();
    }
    let start = Instant::now();
    for _ in 0..iterations {
        terminal.draw(|_| {}).unwrap();
    }
    println!(
        "empty_ratatui iterations={iterations} total_ms={:.3} avg_ms={:.3}",
        start.elapsed().as_secs_f64() * 1000.0,
        start.elapsed().as_secs_f64() * 1000.0 / f64::from(iterations)
    );
}

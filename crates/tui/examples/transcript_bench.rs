use hl_core::AgentEvent;
use hyperlattice::testing::{booted, empty, render};
use hyperlattice::transcript::Transcript;
use std::time::Instant;

fn rich_markdown(sections: usize) -> String {
    let mut text = String::new();
    for index in 0..sections {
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

fn measure_streaming(label: &str, markdown: &str, chunks: usize) {
    let mut state = booted(120, 40);
    let active = state
        .model
        .sessions()
        .find(|session| session.title == "tui-plan")
        .map(|session| session.id)
        .expect("tui-plan exists");
    state.model.active = Some(active);
    let mut streaming = hyperlattice::transcript::Transcript::default();
    streaming.apply(&AgentEvent::UserMessage("stream a rich transcript".into()));
    state.model.transcripts.insert(active, streaming);
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    let chunk_size = markdown.len().div_ceil(chunks);
    let mut offset = 0;
    let started = Instant::now();
    while offset < markdown.len() {
        let end = markdown.len().min(offset + chunk_size);
        let delta = markdown[offset..end].to_owned();
        hyperlattice::app::update(
            &mut state,
            hyperlattice::app::Action::Engine(hl_core::EngineEvent::Agent {
                session: active,
                event: AgentEvent::TextDelta(delta),
            }),
        );
        terminal
            .draw(|frame| hyperlattice::app::view(&state, frame))
            .unwrap();
        offset = end;
    }
    let elapsed = started.elapsed();
    println!(
        "{label}_streaming chunks={chunks} total_ms={:.3} avg_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1000.0 / chunks as f64
    );
}

fn measure_updates(markdown: &str, chunks: usize, draws: bool) {
    let mut state = booted(120, 40);
    let active = state.model.active.expect("fixture has an active session");
    let chunk_size = markdown.len().div_ceil(chunks);
    let mut offset = 0;
    let started = Instant::now();
    while offset < markdown.len() {
        let end = markdown.len().min(offset + chunk_size);
        hyperlattice::app::update(
            &mut state,
            hyperlattice::app::Action::Engine(hl_core::EngineEvent::Agent {
                session: active,
                event: AgentEvent::TextDelta(markdown[offset..end].to_owned()),
            }),
        );
        if draws {
            let _ = render(&state);
        }
        offset = end;
    }
    println!(
        "updates chunks={chunks} draws={draws} total_ms={:.3} avg_us={:.1}",
        started.elapsed().as_secs_f64() * 1000.0,
        started.elapsed().as_secs_f64() * 1_000_000.0 / chunks as f64
    );
}

fn measure_long_streaming(markdown: &str, completed: usize, chunks: usize) {
    let mut state = booted(120, 40);
    let active = state
        .model
        .sessions()
        .find(|session| session.title == "tui-plan")
        .map(|session| session.id)
        .expect("tui-plan exists");
    state.model.active = Some(active);
    let mut streaming = hyperlattice::transcript::Transcript::default();
    for index in 0..completed {
        streaming.apply(&AgentEvent::UserMessage(format!("prompt {index}")));
        streaming.apply(&AgentEvent::TextDelta(markdown.to_owned()));
        streaming.apply(&AgentEvent::TurnEnded(hl_core::StopReason::EndTurn));
    }
    streaming.apply(&AgentEvent::UserMessage(
        "stream after stable history".into(),
    ));
    state.model.transcripts.insert(active, streaming);
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    let chunk_size = markdown.len().div_ceil(chunks);
    let mut offset = 0;
    let started = Instant::now();
    while offset < markdown.len() {
        let end = markdown.len().min(offset + chunk_size);
        hyperlattice::app::update(
            &mut state,
            hyperlattice::app::Action::Engine(hl_core::EngineEvent::Agent {
                session: active,
                event: AgentEvent::TextDelta(markdown[offset..end].to_owned()),
            }),
        );
        terminal
            .draw(|frame| hyperlattice::app::view(&state, frame))
            .unwrap();
        offset = end;
    }
    println!(
        "long_streaming completed={completed} chunks={chunks} total_ms={:.3} avg_ms={:.3}",
        started.elapsed().as_secs_f64() * 1000.0,
        started.elapsed().as_secs_f64() * 1000.0 / chunks as f64
    );
}

fn main() {
    let iterations = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(20);
    let sections = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(18);
    let mut state = booted(120, 40);
    let tui_plan = state
        .model
        .sessions()
        .find(|session| session.title == "tui-plan")
        .map(|session| session.id);
    state.model.active = tui_plan;
    let active = state.model.active.expect("tui-plan exists");
    let mut transcript = Transcript::default();
    let markdown = rich_markdown(sections);
    transcript.apply(&AgentEvent::UserMessage("render a rich transcript".into()));
    transcript.apply(&AgentEvent::TextDelta(markdown.clone()));
    state.model.transcripts.insert(active, transcript);
    println!("rich_transcript_bytes={}", markdown.len());
    measure("rich_transcript", &state, iterations);
    measure_persistent("rich_transcript", &state, iterations);
    measure_streaming("rich_transcript", &markdown, 120);
    measure_updates(&markdown, 1200, false);
    measure_updates(&markdown, 120, false);
    measure_long_streaming(&markdown, 12, 60);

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

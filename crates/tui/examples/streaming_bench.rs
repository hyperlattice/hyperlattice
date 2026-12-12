use hl_core::{AgentEvent, EngineEvent, StopReason};
use hyperlattice::testing::booted;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use std::time::Instant;

fn varied_markdown(markdown: &str, index: usize) -> String {
    markdown.replace("fn summarize", &format!("fn summarize_{index}"))
}

fn repeated_markdown(markdown: &str, count: usize, base: usize) -> String {
    (0..count)
        .map(|index| varied_markdown(markdown, base + index))
        .collect()
}

fn make_state(markdown: &str, repeats: usize) -> hyperlattice::app::AppState {
    let mut state = booted(120, 40);
    let session = state
        .model
        .sessions()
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
            repeated_markdown(markdown, 12, events.len() * 12)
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
    state
}

fn main() {
    let chunks = std::env::args()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    let markdown = include_str!("transcript_bench_fixture.md");
    let repeats = std::env::args()
        .nth(2)
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);
    let mut state = make_state(markdown, repeats);
    let session = state.model.active.expect("active session");
    let text = repeated_markdown(markdown, 12, 9900);
    let chunk_len = text.len().div_ceil(chunks);
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).expect("test terminal");
    let start = Instant::now();
    let mut apply_elapsed = std::time::Duration::ZERO;
    let mut render_elapsed = std::time::Duration::ZERO;
    let mut frames = 0;
    let mut offset = 0;
    while offset < text.len() {
        let mut end = (offset + chunk_len).min(text.len());
        while !text.is_char_boundary(end) {
            end += 1;
        }
        let apply_start = Instant::now();
        state
            .model
            .transcripts
            .get_mut(&session)
            .expect("transcript")
            .apply(&AgentEvent::TextDelta(text[offset..end].to_owned()));
        apply_elapsed += apply_start.elapsed();
        let render_start = Instant::now();
        terminal
            .draw(|frame| hyperlattice::app::view(&state, frame))
            .expect("frame draws");
        render_elapsed += render_start.elapsed();
        frames += 1;
        offset = end;
    }
    let elapsed = start.elapsed();
    println!(
        "stream_bytes={} frames={frames} total_ms={:.3} avg_ms={:.3} apply_ms={:.3} render_ms={:.3}",
        text.len(),
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1000.0 / frames as f64,
        apply_elapsed.as_secs_f64() * 1000.0,
        render_elapsed.as_secs_f64() * 1000.0
    );
}

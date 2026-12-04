use hl_core::{AgentEvent, EngineEvent};
use hyperlattice::app::{Action, update, view};
use hyperlattice::testing::booted;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use std::time::{Duration, Instant};

fn main() {
    let (width, height) = (120u16, 40u16);
    let mut state = booted(width, height);
    let session = state.model.active.unwrap();
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| view(&state, frame)).unwrap();

    let mut chunks = Vec::new();
    for block in 0..48 {
        chunks.push(format!("### Heading {block}\n\n"));
        chunks.push("A paragraph with **bold**, *italic*, `code`, and [links](https://example.com) that keeps wrapping across the terminal width. ".repeat(6));
        chunks.push("\n\n```rust\n".to_string());
        for line in 0..8 {
            chunks.push(format!(
                "fn example_{block}_{line}() {{ println!(\"hello {{}}\", {line}); }}\n"
            ));
        }
        chunks.push("```\n\n".to_string());
    }

    let mut total = Duration::ZERO;
    let mut worst = Duration::ZERO;
    let mut frames = 0;
    for chunk in chunks {
        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TextDelta(chunk),
            }),
        );
        let start = Instant::now();
        terminal.draw(|frame| view(&state, frame)).unwrap();
        let elapsed = start.elapsed();
        total += elapsed;
        worst = worst.max(elapsed);
        frames += 1;
    }
    println!(
        "streamed frames={frames} total={total:?} mean={:?} worst={worst:?}",
        total / frames
    );
}

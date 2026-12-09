use hl_core::{AgentEvent, StopReason};
use hyperlattice::testing::{booted, press, render, type_text};
use std::time::Instant;

fn main() {
    let turns = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(10_000usize);
    let iterations = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(20usize);
    let unicode = std::env::args().nth(3).as_deref() == Some("unicode");
    let mut state = booted(120, 40);
    let session = state.model.active.expect("fixture has an active session");
    let transcript = state.model.transcripts.entry(session).or_default();
    for index in 0..turns {
        transcript.apply(&AgentEvent::UserMessage(format!("question {index}")));
        let answer = if unicode && index % 10 == 0 {
            format!("Café Straße ło answer {index}")
        } else if index % 100 == 0 {
            format!("needle answer {index}")
        } else {
            format!("ordinary answer {index}")
        };
        transcript.apply(&AgentEvent::TextDelta(answer));
        transcript.apply(&AgentEvent::TurnEnded(StopReason::EndTurn));
    }
    let _ = render(&state);
    press(&mut state, "ctrl+f");
    let start = Instant::now();
    let query = if unicode { "cafe" } else { "needle" };
    type_text(&mut state, query);
    let typing = start.elapsed();
    press(&mut state, "enter");
    let start = Instant::now();
    for _ in 0..iterations {
        press(&mut state, "n");
        let _ = render(&state);
    }
    let navigation = start.elapsed();
    println!(
        "turns={turns} query={query:?} typing_ms={:.3} nav_frames={iterations} nav_avg_ms={:.3}",
        typing.as_secs_f64() * 1000.0,
        navigation.as_secs_f64() * 1000.0 / iterations as f64
    );
}

use hl_core::{
    AgentEvent, EngineEvent, StopReason, ToolCall, ToolCallId, ToolContent, ToolKind, ToolStatus,
};
use hyperlattice::testing::{booted, press, render, type_text};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::Instant;

fn make_state(turns: usize, tools_per_turn: usize) -> hyperlattice::app::AppState {
    let mut state = booted(120, 40);
    let session = state
        .model
        .sessions()
        .find(|session| session.title == "tui-plan")
        .expect("fixture session")
        .id;
    state.model.active = Some(session);
    let mut events = Vec::new();
    for turn in 0..turns {
        events.push(AgentEvent::UserMessage(format!(
            "implement benchmark slice {turn}"
        )));
        for tool in 0..tools_per_turn {
            let failed = tool % 17 == 16;
            events.push(AgentEvent::ToolCall(ToolCall {
                id: ToolCallId::new(format!("tool-{turn}-{tool}")),
                kind: ToolKind::Execute,
                title: format!("run validation slice {turn}.{tool}"),
                status: if failed {
                    ToolStatus::Failed
                } else {
                    ToolStatus::Completed
                },
                content: vec![ToolContent::Text(format!(
                    "validation slice {turn}.{tool} produced deterministic output\nwith a second line"
                ))],
            }));
        }
        events.push(AgentEvent::TextDelta(format!(
            "Finished benchmark slice {turn}.\n"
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
    let turns = std::env::args()
        .nth(2)
        .and_then(|v| v.parse().ok())
        .unwrap_or(20);
    let tools_per_turn = std::env::args()
        .nth(3)
        .and_then(|v| v.parse().ok())
        .unwrap_or(12);
    let mode = std::env::args().nth(4).unwrap_or_else(|| "show".into());
    let mut state = make_state(turns, tools_per_turn);
    if mode != "show" {
        type_text(&mut state, &format!("/work {mode}"));
        press(&mut state, "enter");
    }
    let rendered = render(&state);
    let mut hash = DefaultHasher::new();
    rendered.hash(&mut hash);
    let output_hash = hash.finish();
    let output_rows = rendered.lines().count();
    for _ in 0..5 {
        let _ = render(&state);
    }
    let start = Instant::now();
    for _ in 0..iterations {
        let _ = render(&state);
    }
    let elapsed = start.elapsed();
    println!(
        "mode={mode} turns={turns} tools_per_turn={tools_per_turn} iterations={iterations} warm_avg_ms={:.3} output_rows={output_rows} output_hash={output_hash:016x}",
        elapsed.as_secs_f64() * 1000.0 / iterations as f64
    );
}

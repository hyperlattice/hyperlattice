use hl_core::{
    AgentEvent, EngineEvent, StopReason, ToolCall, ToolCallId, ToolContent, ToolKind, ToolStatus,
};
use hyperlattice::testing::{booted, press, render, type_text};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::Instant;

fn turn_events(turn: usize, tools_per_turn: usize) -> Vec<AgentEvent> {
    let mut events = vec![
        AgentEvent::UserMessage(format!("implement benchmark slice {turn}")),
        AgentEvent::TextDelta(format!("Planning benchmark slice {turn}.\n")),
    ];
    for tool in 0..tools_per_turn {
        let failed = tool % 8 == 7;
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
    events
}

fn make_state(
    turns: usize,
    tools_per_turn: usize,
) -> (hyperlattice::app::AppState, hl_core::SessionId) {
    let mut state = booted(120, 40);
    let session = state
        .model
        .sessions()
        .find(|session| session.title == "tui-plan")
        .expect("fixture session")
        .id;
    state.model.active = Some(session);
    state.model.apply(EngineEvent::SessionCleared { session });
    let events: Vec<AgentEvent> = (0..turns)
        .flat_map(|turn| turn_events(turn, tools_per_turn))
        .collect();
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
    assert_eq!(
        state.model.transcripts[&session].items.len(),
        turns * (tools_per_turn + 4),
        "the synthetic history must reach the transcript"
    );
    (state, session)
}

fn configure_mode(state: &mut hyperlattice::app::AppState, mode: &str) {
    if mode != "show" {
        type_text(state, &format!("/work {mode}"));
        press(state, "enter");
    }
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
    let (mut state, _) = make_state(turns, tools_per_turn);
    configure_mode(&mut state, &mode);
    let pristine_transcript = state.transcript.clone();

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
    let warm_avg_ms = start.elapsed().as_secs_f64() * 1000.0 / iterations as f64;

    let mut cold_total = std::time::Duration::ZERO;
    for _ in 0..iterations {
        state.transcript = pristine_transcript.clone();
        let start = Instant::now();
        let _ = render(&state);
        cold_total += start.elapsed();
    }
    let cold_avg_ms = cold_total.as_secs_f64() * 1000.0 / iterations as f64;

    let base_turns = turns.saturating_sub(1);
    let (mut incremental_state, incremental_session) = make_state(base_turns, tools_per_turn);
    configure_mode(&mut incremental_state, &mode);
    let _ = render(&incremental_state);
    let model_checkpoint = incremental_state.model.clone();
    let transcript_checkpoint = incremental_state.transcript.clone();
    let increment = turn_events(base_turns, tools_per_turn);
    let mut incremental_total = std::time::Duration::ZERO;
    for _ in 0..iterations {
        incremental_state.model = model_checkpoint.clone();
        incremental_state.transcript = transcript_checkpoint.clone();
        for event in increment.clone() {
            incremental_state.model.apply(EngineEvent::Agent {
                session: incremental_session,
                event,
            });
        }
        let start = Instant::now();
        let _ = render(&incremental_state);
        incremental_total += start.elapsed();
    }
    let incremental_avg_ms = incremental_total.as_secs_f64() * 1000.0 / iterations as f64;

    println!(
        "mode={mode} turns={turns} tools_per_turn={tools_per_turn} iterations={iterations} warm_avg_ms={warm_avg_ms:.3} cold_avg_ms={cold_avg_ms:.3} incremental_avg_ms={incremental_avg_ms:.3} output_rows={output_rows} output_hash={output_hash:016x}"
    );
}

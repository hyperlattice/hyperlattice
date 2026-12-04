use hl_core::{
    AgentEvent, EngineEvent, StopReason, ToolCall, ToolCallId, ToolContent, ToolKind, ToolStatus,
    ToolUpdate,
};
use hyperlattice::testing::booted;
use std::time::{Duration, Instant};

fn history(turns: usize, payload: usize) -> Vec<AgentEvent> {
    let output = "x".repeat(payload);
    let mut events = Vec::new();
    for turn in 0..turns {
        let id = ToolCallId(format!("tool-{turn}"));
        events.push(AgentEvent::UserMessage(format!("turn {turn}")));
        events.push(AgentEvent::ToolCall(ToolCall {
            id: id.clone(),
            kind: ToolKind::Execute,
            title: "cargo test".into(),
            status: ToolStatus::InProgress,
            content: Vec::new(),
        }));
        events.push(AgentEvent::ToolUpdate(ToolUpdate {
            id,
            status: Some(ToolStatus::Completed),
            title: None,
            content: Some(vec![ToolContent::Terminal {
                command: "cargo test".into(),
                output: output.clone(),
                exit_code: Some(0),
            }]),
        }));
        events.push(AgentEvent::TextDelta(output.clone()));
        events.push(AgentEvent::TurnEnded(StopReason::EndTurn));
    }
    events
}

fn main() {
    let iterations: usize = std::env::args()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(20);
    let turns: usize = std::env::args()
        .nth(2)
        .and_then(|v| v.parse().ok())
        .unwrap_or(200);
    let payload: usize = std::env::args()
        .nth(3)
        .and_then(|v| v.parse().ok())
        .unwrap_or(64 * 1024);
    let base = booted(120, 40);
    let session = base
        .model
        .sessions()
        .find(|session| session.title == "tui-plan")
        .expect("fixture session")
        .id;
    let mut history_elapsed = Duration::ZERO;
    let mut stream_elapsed = Duration::ZERO;
    for _ in 0..iterations {
        let events = history(turns, payload);
        let mut model = booted(120, 40).model;
        let start = Instant::now();
        model.apply(EngineEvent::History { session, events });
        history_elapsed += start.elapsed();
        drop(model);

        let events = history(turns, payload);
        let mut model = booted(120, 40).model;
        let start = Instant::now();
        for event in events {
            model.apply(EngineEvent::Agent { session, event });
        }
        stream_elapsed += start.elapsed();
    }
    println!(
        "turns={turns} payload_bytes={payload} history_avg_ms={:.3} stream_avg_ms={:.3}",
        history_elapsed.as_secs_f64() * 1000.0 / iterations as f64,
        stream_elapsed.as_secs_f64() * 1000.0 / iterations as f64,
    );
}

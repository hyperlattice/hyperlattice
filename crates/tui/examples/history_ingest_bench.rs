use hl_core::{AgentEvent, EngineEvent, StopReason, ToolCall, ToolCallId, ToolContent, ToolKind};
use hl_core::{ToolStatus, ToolUpdate};
use hyperlattice::testing::booted;
use std::time::{Duration, Instant};

fn history(turns: usize, payload: usize) -> Vec<AgentEvent> {
    let output = "cargo build output line with diagnostics\n".repeat(payload / 41 + 1);
    let mut events = Vec::with_capacity(turns * 6);
    for turn in 0..turns {
        let id = ToolCallId::new(format!("tool-{turn}"));
        events.push(AgentEvent::UserMessage(format!("turn {turn}")));
        events.push(AgentEvent::ThoughtDelta(output[..payload / 4].to_owned()));
        events.push(AgentEvent::ToolCall(ToolCall {
            id: id.clone(),
            kind: ToolKind::Execute,
            title: "cargo build".into(),
            status: ToolStatus::InProgress,
            content: Vec::new(),
        }));
        events.push(AgentEvent::ToolUpdate(ToolUpdate {
            id,
            status: Some(ToolStatus::Completed),
            title: None,
            content: Some(vec![ToolContent::Terminal {
                command: "cargo build".into(),
                output: output.clone(),
                exit_code: Some(0),
            }]),
        }));
        events.push(AgentEvent::TextDelta(output[..payload / 2].to_owned()));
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
        .unwrap_or(500);
    let payload: usize = std::env::args()
        .nth(3)
        .and_then(|v| v.parse().ok())
        .unwrap_or(16 * 1024);
    let mut state = booted(120, 40);
    let session = state.model.sessions().next().expect("fixture session").id;
    let mut history_time = Duration::ZERO;
    let mut stream_time = Duration::ZERO;
    for _ in 0..iterations {
        let events = history(turns, payload);
        let started = Instant::now();
        state.model.apply(EngineEvent::History { session, events });
        history_time += started.elapsed();

        let events = history(turns, payload);
        let started = Instant::now();
        for event in events {
            state.model.apply(EngineEvent::Agent { session, event });
        }
        stream_time += started.elapsed();
    }
    println!(
        "turns={turns} payload_bytes={payload} history_avg_ms={:.3} stream_avg_ms={:.3}",
        history_time.as_secs_f64() * 1000.0 / iterations as f64,
        stream_time.as_secs_f64() * 1000.0 / iterations as f64,
    );
}

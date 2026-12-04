use hl_core::{AgentEvent, EngineEvent, StopReason, ToolCall, ToolCallId, ToolContent, ToolKind};
use hl_core::{ToolStatus, ToolUpdate};
use hyperlattice::testing::booted;
use std::time::{Duration, Instant};

fn turn(index: usize) -> Vec<AgentEvent> {
    let id = ToolCallId::new(format!("tool-{index}"));
    vec![
        AgentEvent::UserMessage(format!("prompt {index} ").repeat(64)),
        AgentEvent::ToolCall(ToolCall {
            id: id.clone(),
            kind: ToolKind::Execute,
            title: format!("cargo test {index}"),
            status: ToolStatus::InProgress,
            content: vec![ToolContent::Text("running\n".repeat(512))],
        }),
        AgentEvent::ToolUpdate(ToolUpdate {
            id,
            status: Some(ToolStatus::Completed),
            title: None,
            content: Some(vec![ToolContent::Terminal {
                command: "cargo test".into(),
                output: "test result: ok\n".repeat(2048),
                exit_code: Some(0),
            }]),
        }),
        AgentEvent::ShellOutput {
            command: "git diff".into(),
            output: "+changed line\n".repeat(2048),
            exit_code: Some(0),
            local_only: false,
            verification: false,
        },
        AgentEvent::TextDelta(format!("## Answer {index}\n\n") + &"word ".repeat(4096)),
        AgentEvent::TurnEnded(StopReason::EndTurn),
    ]
}

fn main() {
    let turns = std::env::args()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(200);
    let iterations = std::env::args()
        .nth(2)
        .and_then(|v| v.parse().ok())
        .unwrap_or(20);
    let mut state = booted(120, 40);
    let session = state.model.active.unwrap();
    let mut history = Duration::ZERO;
    let mut streaming = Duration::ZERO;
    for _ in 0..iterations {
        let events: Vec<_> = (0..turns).flat_map(turn).collect();
        let start = Instant::now();
        state.model.apply(EngineEvent::History { session, events });
        history += start.elapsed();

        let events: Vec<_> = (0..turns).flat_map(turn).collect();
        state.model.apply(EngineEvent::SessionCleared { session });
        let start = Instant::now();
        for event in events {
            state.model.apply(EngineEvent::Agent { session, event });
        }
        streaming += start.elapsed();
    }
    println!(
        "turns={turns} iterations={iterations} history_avg_ms={:.3} streaming_avg_ms={:.3}",
        history.as_secs_f64() * 1000.0 / iterations as f64,
        streaming.as_secs_f64() * 1000.0 / iterations as f64
    );
}

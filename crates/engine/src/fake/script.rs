use hl_core::{
    AgentEvent, FileDiff, PermissionKind, PermissionOption, PlanItem, PlanStatus, ProviderError,
    RequestId, StopReason, ToolCall, ToolCallId, ToolContent, ToolKind, ToolStatus, ToolUpdate,
};
use std::path::PathBuf;

const OLD_AUTH: &str = "\
pub async fn refresh(client: &Client, token: &Token) -> Result<Token> {
    let response = client.post(REFRESH_URL).json(token).send().await?;
    Ok(response.json().await?)
}
";

const NEW_AUTH: &str = "\
pub async fn refresh(client: &Client, token: &Token) -> Result<Token> {
    let mut delay = Duration::from_millis(200);
    for attempt in 1..=MAX_ATTEMPTS {
        match client.post(REFRESH_URL).json(token).send().await {
            Ok(response) => return Ok(response.json().await?),
            Err(error) if attempt == MAX_ATTEMPTS => return Err(error.into()),
            Err(_) => tokio::time::sleep(delay).await,
        }
        delay *= 2;
    }
    unreachable!()
}
";

const NEW_RETRY: &str = "\
pub const MAX_ATTEMPTS: u32 = 3;
";

const TEST_OUTPUT: &str = "\
   Compiling api v0.4.2
    Finished `test` profile in 6.31s
     Running unittests src/lib.rs

running 12 tests
test auth::tests::refresh_retries_three_times ... ok
test auth::tests::refresh_returns_first_success ... ok
test result: ok. 12 passed; 0 failed; 0 ignored
";

const SUMMARY: &str = "\
## Done

The token refresh now retries with backoff.

- `src/auth.rs` retries up to **three** times and doubles the delay each time.
- `src/retry.rs` holds the attempt limit.

```rust
pub const MAX_ATTEMPTS: u32 = 3;
```

All 12 tests pass.
";

fn tool_id(turn: u32, name: &str) -> ToolCallId {
    ToolCallId::new(format!("turn{turn}-{name}"))
}

fn stream(text: &str) -> impl Iterator<Item = AgentEvent> + '_ {
    text.split_inclusive(' ')
        .map(|chunk| AgentEvent::TextDelta(chunk.to_owned()))
}

fn plan(statuses: [PlanStatus; 3]) -> AgentEvent {
    let steps = [
        "Read the token refresh code",
        "Add retry with backoff",
        "Run the tests",
    ];
    AgentEvent::Plan(
        steps
            .into_iter()
            .zip(statuses)
            .map(|(content, status)| PlanItem {
                content: content.into(),
                status,
            })
            .collect(),
    )
}

pub fn turn_events(prompt: &str, turn: u32) -> Vec<AgentEvent> {
    if prompt.to_lowercase().contains("fail") {
        return failing_turn(turn);
    }
    let mut events = vec![
        AgentEvent::ThoughtDelta("The token refresh has no retry. ".into()),
        AgentEvent::ThoughtDelta("I should read src/auth.rs before I change it.".into()),
    ];
    events.extend(stream(
        "I'll start by reading `src/auth.rs` to see how the token refresh works.\n\n",
    ));
    events.extend([
        plan([
            PlanStatus::InProgress,
            PlanStatus::Pending,
            PlanStatus::Pending,
        ]),
        AgentEvent::ToolCall(ToolCall {
            id: tool_id(turn, "read"),
            kind: ToolKind::Read,
            title: "Read src/auth.rs".into(),
            status: ToolStatus::InProgress,
            content: Vec::new(),
        }),
        AgentEvent::ToolUpdate(ToolUpdate {
            id: tool_id(turn, "read"),
            status: Some(ToolStatus::Completed),
            title: None,
            content: Some(vec![ToolContent::Text("142 lines".into())]),
        }),
        AgentEvent::ToolCall(ToolCall {
            id: tool_id(turn, "search"),
            kind: ToolKind::Search,
            title: "Search for `refresh`".into(),
            status: ToolStatus::Completed,
            content: vec![ToolContent::Text("3 matches in 2 files".into())],
        }),
        plan([
            PlanStatus::Completed,
            PlanStatus::InProgress,
            PlanStatus::Pending,
        ]),
        AgentEvent::ToolCall(ToolCall {
            id: tool_id(turn, "edit"),
            kind: ToolKind::Edit,
            title: "Edit src/auth.rs".into(),
            status: ToolStatus::Completed,
            content: vec![ToolContent::Diff(FileDiff {
                path: PathBuf::from("src/auth.rs"),
                old_text: Some(OLD_AUTH.into()),
                new_text: NEW_AUTH.into(),
            })],
        }),
        AgentEvent::Diff(FileDiff {
            path: PathBuf::from("src/retry.rs"),
            old_text: None,
            new_text: NEW_RETRY.into(),
        }),
        plan([
            PlanStatus::Completed,
            PlanStatus::Completed,
            PlanStatus::InProgress,
        ]),
    ]);
    events.extend(stream(
        "The refresh now retries up to three times. Next I'll run the tests.\n\n",
    ));
    events.extend([
        AgentEvent::ToolCall(ToolCall {
            id: tool_id(turn, "test"),
            kind: ToolKind::Execute,
            title: "cargo test".into(),
            status: ToolStatus::Pending,
            content: Vec::new(),
        }),
        AgentEvent::PermissionRequest {
            id: RequestId::new(format!("turn{turn}-permission")),
            tool_call: Some(tool_id(turn, "test")),
            title: "Run `cargo test`?".into(),
            options: vec![
                PermissionOption {
                    id: "allow-once".into(),
                    label: "Allow once".into(),
                    kind: PermissionKind::AllowOnce,
                },
                PermissionOption {
                    id: "allow-always".into(),
                    label: "Always allow".into(),
                    kind: PermissionKind::AllowAlways,
                },
                PermissionOption {
                    id: "reject-once".into(),
                    label: "Reject".into(),
                    kind: PermissionKind::RejectOnce,
                },
            ],
        },
    ]);
    events
}

pub fn after_permission(allowed: bool, turn: u32) -> Vec<AgentEvent> {
    let mut events = Vec::new();
    if allowed {
        events.extend([
            AgentEvent::ToolUpdate(ToolUpdate {
                id: tool_id(turn, "test"),
                status: Some(ToolStatus::InProgress),
                title: None,
                content: None,
            }),
            AgentEvent::ToolUpdate(ToolUpdate {
                id: tool_id(turn, "test"),
                status: Some(ToolStatus::Completed),
                title: None,
                content: Some(vec![ToolContent::Terminal {
                    command: "cargo test".into(),
                    output: TEST_OUTPUT.into(),
                    exit_code: Some(0),
                }]),
            }),
            plan([PlanStatus::Completed; 3]),
        ]);
        events.extend(stream(SUMMARY));
    } else {
        events.push(AgentEvent::ToolUpdate(ToolUpdate {
            id: tool_id(turn, "test"),
            status: Some(ToolStatus::Failed),
            title: None,
            content: Some(vec![ToolContent::Text("Rejected by the user".into())]),
        }));
        events.extend(stream(
            "I did not run the tests. Run `cargo test` yourself to confirm the change.",
        ));
    }
    events.push(AgentEvent::TurnEnded(StopReason::EndTurn));
    events
}

fn failing_turn(turn: u32) -> Vec<AgentEvent> {
    let mut events = vec![AgentEvent::ThoughtDelta(
        "The deploy log should say which step broke.".into(),
    )];
    events.extend(stream("I'll check the deployment status first.\n\n"));
    events.extend([
        AgentEvent::ToolCall(ToolCall {
            id: tool_id(turn, "fetch"),
            kind: ToolKind::Fetch,
            title: "Fetch https://status.example.com/deploys".into(),
            status: ToolStatus::Failed,
            content: vec![ToolContent::Text("connection timed out".into())],
        }),
        AgentEvent::Error(ProviderError {
            message:
                "The provider closed the connection. Check your network and send the message again."
                    .into(),
            retryable: true,
        }),
    ]);
    events
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_normal_turn_stops_at_a_permission_request() {
        let events = turn_events("add retry", 3);
        assert!(matches!(
            events.last(),
            Some(AgentEvent::PermissionRequest { id, .. }) if id.0 == "turn3-permission"
        ));
    }

    #[test]
    fn both_permission_outcomes_end_the_turn() {
        for allowed in [true, false] {
            assert_eq!(
                after_permission(allowed, 1).last(),
                Some(&AgentEvent::TurnEnded(StopReason::EndTurn))
            );
        }
    }

    #[test]
    fn a_failing_turn_ends_in_an_error() {
        assert!(matches!(
            turn_events("why did it FAIL", 1).last(),
            Some(AgentEvent::Error(_))
        ));
    }
}

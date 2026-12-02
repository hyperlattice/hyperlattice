use super::*;
use crate::app::update as dispatch;
use crate::testing::{booted, press, render};
use hl_core::{EngineEvent, ToolKind, ToolStatus};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const TURNS: usize = 120;

fn reply(turn: usize) -> String {
    let mut text = format!(
        "## Step {turn}: refactor the **parser** module\n\n\
         The `Parser` type now owns its [buffer](https://example.com/{turn}) and \
         returns *borrowed* tokens, which removes a copy on every call. This is a long \
         paragraph that wraps at narrow terminal widths so that the wrapping code runs \
         for every row the transcript draws, including ~~old~~ notes.\n\n\
         1. Move the lexer into `lexer.rs`\n2. Keep the public API stable\n\
         3. Add tests for `peek` and `next`\n\n\
         - [x] benchmarks\n- [ ] docs\n\n\
         > Note: the cache is invalidated when the source changes.\n\n\
         ```rust\n\
         pub struct Parser<'a> {{\n    source: &'a str,\n    position: usize,\n}}\n\n\
         impl<'a> Parser<'a> {{\n    pub fn new(source: &'a str) -> Self {{\n        \
         Self {{ source, position: 0 }}\n    }}\n\n    \
         pub fn peek(&self) -> Option<char> {{\n        \
         self.source[self.position..].chars().next()\n    }}\n\n    \
         // advance by one character\n    pub fn next(&mut self) -> Option<char> {{\n        \
         let c = self.peek()?;\n        self.position += c.len_utf8();\n        Some(c)\n    }}\n}}\n\
         ```\n\n\
         ```python\ndef total(items):\n    \"\"\"Sum the prices.\"\"\"\n    \
         return sum(item.price for item in items if item.price > {turn})\n```\n\n"
    );
    if turn.is_multiple_of(4) {
        text.push_str(
            "The cost is $O(n \\log n)$ and the bound is\n\n$$\\sum_{i=1}^{n} \\frac{1}{i^2} \\le 2$$\n\n",
        );
    }
    if turn.is_multiple_of(10) {
        text.push_str("```mermaid\nflowchart LR\nA[Lexer] --> B[Parser]\nB --> C[AST]\n```\n\n");
    }
    text.push_str("Run `cargo test` to check it.");
    text
}

fn transcript() -> Transcript {
    let mut items = Vec::new();
    for turn in 0..TURNS {
        items.push(Item::User(format!(
            "Please refactor step {turn} and explain what changed in the parser and the lexer."
        )));
        items.push(Item::Thought(format!(
            "I should read the parser first, then edit step {turn}."
        )));
        items.push(Item::Tool(ToolCall {
            id: ToolCallId::new(format!("read-{turn}")),
            kind: ToolKind::Read,
            title: format!("src/parser/step{turn}.rs"),
            status: ToolStatus::Completed,
            content: vec![ToolContent::Text("fn main() {}\n".repeat(8))],
        }));
        items.push(Item::Tool(ToolCall {
            id: ToolCallId::new(format!("run-{turn}")),
            kind: ToolKind::Execute,
            title: "cargo test -p parser".into(),
            status: ToolStatus::Completed,
            content: vec![ToolContent::Terminal {
                command: "cargo test -p parser".into(),
                output: (0..12).map(|i| format!("test case_{i} ... ok\n")).collect(),
                exit_code: Some(0),
            }],
        }));
        items.push(Item::Diff(FileDiff {
            path: PathBuf::from(format!("src/parser/step{turn}.rs")),
            old_text: Some((0..20).map(|i| format!("let a{i} = {i};\n")).collect()),
            new_text: (0..20)
                .map(|i| format!("let a{i} = {};\n", i * 2))
                .collect(),
        }));
        items.push(Item::Assistant(reply(turn)));
        items.push(Item::TurnEnd(StopReason::EndTurn));
    }
    Transcript {
        items,
        ..Transcript::default()
    }
}

fn loaded(width: u16, height: u16) -> crate::app::AppState {
    let mut state = booted(width, height);
    press(&mut state, "alt+1");
    let session = state.model.active.unwrap();
    state.model.transcripts.insert(session, transcript());
    state
}

fn digest(rows: &RowSet) -> u64 {
    let mut hasher = DefaultHasher::new();
    for row in rows.iter() {
        format!("{:?}", row.line).hash(&mut hasher);
        row.fold.hash(&mut hasher);
        row.user_marker.hash(&mut hasher);
        row.copy.as_deref().hash(&mut hasher);
    }
    hasher.finish()
}

fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort();
    samples[samples.len() / 2]
}

fn time(iterations: usize, mut run: impl FnMut()) -> Duration {
    run();
    median(
        (0..iterations)
            .map(|_| {
                let start = Instant::now();
                run();
                start.elapsed()
            })
            .collect(),
    )
}

#[test]
#[ignore = "timing harness: cargo test --release -p hyperlattice transcript::bench -- --ignored --nocapture"]
fn long_transcript_render_timings() {
    let iterations = 30;
    println!(
        "transcript: {TURNS} turns, {} items",
        transcript().items.len()
    );
    for (width, height) in [(80, 40), (120, 40), (200, 60)] {
        let mut state = loaded(width, height);
        let session = state.model.active.unwrap();
        let rows = |state: &crate::app::AppState, verbose: bool| {
            let view = State {
                verbose,
                ..State::default()
            };
            all_rows(
                &view,
                &state.model,
                Some(session),
                &state.keymap,
                &state.theme,
                width,
            )
        };
        let count = rows(&state, false).len();
        let folded = digest(&rows(&state, false));
        let verbose = digest(&rows(&state, true));
        let build = time(iterations, || {
            std::hint::black_box(rows(&state, false));
        });
        let frame = time(iterations, || {
            std::hint::black_box(render(&state));
        });
        let scroll = time(iterations, || {
            dispatch(
                &mut state,
                Action::Command(Command::new("transcript.scrollUp")),
            );
            std::hint::black_box(render(&state));
        });
        let mut turn = 0;
        let stream = time(iterations, || {
            turn += 1;
            dispatch(
                &mut state,
                Action::Engine(EngineEvent::Agent {
                    session,
                    event: AgentEvent::TextDelta(format!(" streamed word {turn}")),
                }),
            );
            std::hint::black_box(render(&state));
        });
        println!(
            "{width}x{height}: rows={count} all_rows={build:?} frame={frame:?} scroll+frame={scroll:?} stream+frame={stream:?} digest={folded:016x}/{verbose:016x}"
        );
    }
}

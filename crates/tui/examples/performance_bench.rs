//! One operation per process so a parent can also measure peak working set.
use hl_core::{AgentEvent, EngineEvent, StopReason, ToolCall, ToolCallId, ToolKind, ToolStatus};
use hl_engine::orchestrator::{OutputCursor, scan_stderr};
use hyperlattice::app::{Action, Effect, update};
use hyperlattice::terminal::{Msg, Operation};
use hyperlattice::testing::{booted, press, render, type_text};
use std::io::Write;
use std::time::Instant;
use xxhash_rust::xxh64::xxh64;

// Count allocation traffic in a separate test executable so allocator
// instrumentation never changes the latency or working-set measurements.
#[cfg(test)]
#[global_allocator]
static ALLOCATOR: &stats_alloc::StatsAlloc<std::alloc::System> = &stats_alloc::INSTRUMENTED_SYSTEM;

#[cfg(test)]
fn allocations(case: &str, start: stats_alloc::Stats) {
    let delta = ALLOCATOR.stats() - start;
    println!(
        "case={case} allocations={} reallocations={} allocated_bytes={} freed_bytes={}",
        delta.allocations, delta.reallocations, delta.bytes_allocated, delta.bytes_deallocated
    );
}

#[test]
fn profile_allocations() {
    stderr_log();
    capture();
    resync();
    transcript(false);
    transcript(true);
    ascii_table();
}

fn report(start: Instant, output: &str) {
    let elapsed = start.elapsed().as_nanos();
    println!(
        "ns={elapsed} bytes={} hash={:016x}",
        output.len(),
        xxh64(output.as_bytes(), 0)
    );
}

fn transcript(zen: bool) {
    let mut state = booted(120, 40);
    let session = state
        .model
        .sessions()
        .find(|s| s.title == "tui-plan")
        .unwrap()
        .id;
    state.model.active = Some(session);
    // History reconciliation keeps non-overlapping local turns.
    state.model.transcripts.remove(&session);
    let mut events = Vec::new();
    for turn in 0..if zen { 24 } else { 1 } {
        events.push(AgentEvent::UserMessage(format!("Check build {turn}")));
        let paragraphs = if zen { 1024 } else { 2048 };
        let body = (0..paragraphs)
            .map(|i| format!("Block {turn}.{i} **build log** with an example of a dependency and its progress on the current worker. More details in the log.\n\n"))
            .collect();
        events.push(AgentEvent::TextDelta(body));
        events.push(AgentEvent::ToolCall(ToolCall {
            id: ToolCallId::new(format!("tool-{turn}")),
            kind: ToolKind::Execute,
            title: "build".into(),
            status: ToolStatus::Completed,
            content: Vec::new(),
        }));
        events.push(AgentEvent::TextDelta(format!("Finished build {turn}")));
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
    if zen {
        type_text(&mut state, "/work zen");
        press(&mut state, "enter");
    }
    #[cfg(test)]
    let initial = ALLOCATOR.stats();
    let start = Instant::now();
    let screen = render(&state);
    #[cfg(test)]
    allocations(if zen { "zen" } else { "markdown" }, initial);
    report(start, &screen);
    assert!(
        screen.contains(if zen {
            "Finished build 23"
        } else {
            "Finished build 0"
        }),
        "{screen}"
    );
    assert_eq!(screen.contains("Block "), !zen);
}

fn ascii_table() {
    let mut state = booted(120, 40);
    let session = state
        .model
        .sessions()
        .find(|s| s.title == "tui-plan")
        .unwrap()
        .id;
    state.model.active = Some(session);
    state.model.transcripts.remove(&session);
    let mut table = String::from(
        "| Item | Owner | Status | Count | Detail |\n| --- | --- | --- | --- | --- |\n",
    );
    for row in 0..2048 {
        let detail = format!("/tmp/build/{row:04}/{}", "very-long-log-segment-".repeat(8));
        table.push_str(&format!(
            "| build-log-entry-{row:04} | worker-{:02} | complete | {} | {detail} |\n",
            row % 16,
            row * 17
        ));
    }
    state.model.apply(EngineEvent::History {
        session,
        events: vec![
            AgentEvent::UserMessage("Show the build table".into()),
            AgentEvent::TextDelta(table),
            AgentEvent::TurnEnded(StopReason::EndTurn),
        ],
        complete: true,
        base_seq: 0,
        next_seq: 0,
        cursor_hash: 0,
        reset: true,
        speculative_tail: false,
        has_more: false,
    });
    #[cfg(test)]
    let initial = ALLOCATOR.stats();
    let start = Instant::now();
    let screen = render(&state);
    #[cfg(test)]
    allocations("ascii-table", initial);
    report(start, &screen);
    assert!(screen.contains("build-log-entry-"), "{screen}");
}

fn capture() {
    let mut parser = vt100::Parser::new(24, 80, 2000);
    let input: String = (0..2024)
        .map(|i| format!("worker {i:04} completed its build\r\n"))
        .collect();
    parser.process(input.trim_end().as_bytes());
    assert_eq!(parser.screen().scrollback_rows(), 2000);
    #[cfg(test)]
    let initial = ALLOCATOR.stats();
    let start = Instant::now();
    let output = hl_mux::render::capture_text(parser.screen(), true, true);
    #[cfg(test)]
    allocations("capture", initial);
    report(start, &output);
    assert_eq!(output, input.replace("\r\n", "\n"));
}

fn resync() {
    let mut state = booted(120, 40);
    let [Effect::Terminal(Operation::Spawn { pane, .. })] = press(&mut state, "ctrl+alt+d")[..]
    else {
        panic!("expected shell spawn");
    };
    let input: String = (0..2000)
        .map(|i| format!("worker {i:04} done\r\n"))
        .collect();
    update(
        &mut state,
        Action::Terminal(Msg::Output {
            pane,
            len: input.len(),
            bytes: input.into_bytes().into(),
        }),
    );
    #[cfg(test)]
    let initial = ALLOCATOR.stats();
    let start = Instant::now();
    update(
        &mut state,
        Action::Terminal(Msg::Resync {
            pane,
            bytes: b"new baseline\r\n".to_vec(),
            scrollback_complete: false,
        }),
    );
    let screen = render(&state);
    #[cfg(test)]
    allocations("resync", initial);
    report(start, &screen);
    assert!(screen.contains("new baseline"));
    assert!(hyperlattice::terminal::shell_tasks(&state.terminal)[0].scrollback_rows >= 1900);
}

fn stderr_log() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    let block = vec![b'x'; 1024 * 1024];
    for _ in 0..32 {
        file.write_all(&block).unwrap();
    }
    file.write_all(b"\nworker failed\n").unwrap();
    file.flush().unwrap();
    let mut cursor = OutputCursor::default();
    #[cfg(test)]
    let initial = ALLOCATOR.stats();
    let start = Instant::now();
    let delta = scan_stderr(file.path(), &mut cursor).unwrap();
    #[cfg(test)]
    allocations("stderr", initial);
    report(start, cursor.last_error.as_deref().unwrap());
    assert_eq!(delta, file.as_file().metadata().unwrap().len());
    assert_eq!(delta, cursor.stderr_offset);
    assert_eq!(cursor.last_error.as_deref(), Some("worker failed"));
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("zen") => transcript(true),
        Some("markdown") => transcript(false),
        Some("ascii-table") => ascii_table(),
        Some("capture") => capture(),
        Some("resync") => resync(),
        Some("stderr") => stderr_log(),
        _ => panic!("expected zen, markdown, ascii-table, capture, resync or stderr"),
    }
}

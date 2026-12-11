use hyperlattice::app::{Action, Effect, update};
use hyperlattice::terminal::{Msg, Operation};
use hyperlattice::testing::{booted, press};
use std::time::Instant;

fn persistent(label: &str, state: &hyperlattice::app::AppState, iterations: u32) {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    for _ in 0..2 {
        terminal
            .draw(|frame| hyperlattice::app::view(state, frame))
            .unwrap();
    }
    let started = Instant::now();
    for _ in 0..iterations {
        terminal
            .draw(|frame| hyperlattice::app::view(state, frame))
            .unwrap();
    }
    println!(
        "{label} iterations={iterations} total_ms={:.3} avg_ms={:.3}",
        started.elapsed().as_secs_f64() * 1000.0,
        started.elapsed().as_secs_f64() * 1000.0 / f64::from(iterations)
    );
}

fn main() {
    let iterations = std::env::args()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(100);
    let mut state = booted(120, 40);
    let [Effect::Terminal(Operation::Spawn { pane, .. })] = press(&mut state, "ctrl+alt+d")[..]
    else {
        panic!("expected shell spawn");
    };
    persistent("terminal_empty", &state, iterations);
    let mut output = String::new();
    for index in 0..2400 {
        output.push_str(&format!(
            "line {index}: plain terminal output with enough text to fill rows\r\n"
        ));
    }
    for chunk in output.as_bytes().chunks(8192) {
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane,
                len: chunk.len(),
                bytes: chunk.to_vec().into(),
            }),
        );
    }
    persistent("terminal_filled", &state, iterations);
}

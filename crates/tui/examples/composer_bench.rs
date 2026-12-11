use hyperlattice::app;
use hyperlattice::paths::Paths;
use hyperlattice::runtime::prepare_large_paste;
use hyperlattice::testing::booted;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use std::time::Instant;

fn main() {
    let size = std::env::args()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(20_000);
    let frames = std::env::args()
        .nth(2)
        .and_then(|v| v.parse().ok())
        .unwrap_or(200);
    let mut state = booted(120, 40);
    let text = "abcdefghij ".repeat(size / 11 + 1);
    let text = &text[..size];
    let dirs = tempfile::tempdir().unwrap();
    let paths = Paths {
        config: dirs.path().join("config"),
        data: dirs.path().join("data"),
    };
    let (actions, _inbox) = tokio::sync::mpsc::unbounded_channel();
    let action = prepare_large_paste(
        &state,
        app::Action::Paste(text.to_owned()),
        &paths,
        &actions,
    );
    app::update(&mut state, action);
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    terminal.draw(|frame| app::view(&state, frame)).unwrap();
    let start = Instant::now();
    for _ in 0..frames {
        terminal.draw(|frame| app::view(&state, frame)).unwrap();
    }
    println!(
        "composer_bytes={size} frames={frames} avg_ms={:.4}",
        start.elapsed().as_secs_f64() * 1000.0 / frames as f64
    );
}

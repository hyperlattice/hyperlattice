use hyperlattice::app;
use hyperlattice::paths::Paths;
use hyperlattice::runtime::prepare_large_paste;
use hyperlattice::testing::booted;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use sha2::{Digest, Sha256};
use std::io::Read as _;
use std::time::Instant;

fn file_hash(path: &std::path::Path) -> sha2::digest::Output<Sha256> {
    let mut file = std::fs::File::open(path).unwrap();
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).unwrap();
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    hash.finalize()
}

fn pasted_file(data: &std::path::Path) -> Option<std::path::PathBuf> {
    let mut files: Vec<_> = std::fs::read_dir(data.join("pasted-text"))
        .ok()?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("paste-") && name.ends_with(".txt"))
        })
        .collect();
    (files.len() == 1).then(|| files.remove(0))
}

fn main() {
    let size = std::env::args()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(20_000);
    let frames = std::env::args()
        .nth(2)
        .and_then(|v| v.parse().ok())
        .unwrap_or(200);
    let verify = std::env::args().nth(3).is_some_and(|v| v == "verify");
    let mut state = booted(120, 40);
    let text = "abcdefghij ".repeat(size / 11 + 1);
    let text = &text[..size];
    let expected_hash = verify.then(|| Sha256::digest(text.as_bytes()));
    let dirs = tempfile::tempdir().unwrap();
    let paths = Paths {
        config: dirs.path().join("config"),
        data: dirs.path().join("data"),
    };
    let (actions, _inbox) = tokio::sync::mpsc::unbounded_channel();
    let paste_start = Instant::now();
    let action = prepare_large_paste(
        &state,
        app::Action::Paste(text.to_owned()),
        &paths,
        &actions,
    );
    app::update(&mut state, action);
    let paste_ms = paste_start.elapsed().as_secs_f64() * 1000.0;

    let paste_path = verify.then(|| pasted_file(&paths.data)).flatten();
    let content_matches = paste_path
        .as_ref()
        .zip(expected_hash.as_ref())
        .is_some_and(|(path, expected)| file_hash(path) == *expected);
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    terminal.draw(|frame| app::view(&state, frame)).unwrap();
    let start = Instant::now();
    for _ in 0..frames {
        terminal.draw(|frame| app::view(&state, frame)).unwrap();
    }
    let render_ms = start.elapsed().as_secs_f64() * 1000.0 / frames as f64;

    let submitted_attachment = paste_path.as_ref().is_some_and(|path| {
        app::update(
            &mut state,
            app::Action::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        )
        .iter()
        .any(|effect| {
            matches!(
                effect,
                app::Effect::Engine(hl_core::EngineCommand::Prompt { attachments, .. })
                    if attachments.contains(&hl_core::Attachment::File(path.clone()))
            )
        })
    });
    let equivalent = content_matches && submitted_attachment;
    if verify {
        println!(
            "composer_bytes={size} frames={frames} paste_ms={paste_ms:.4} avg_ms={render_ms:.4} equivalent={equivalent}"
        );
    } else {
        println!(
            "composer_bytes={size} frames={frames} paste_ms={paste_ms:.4} avg_ms={render_ms:.4}"
        );
    }
}

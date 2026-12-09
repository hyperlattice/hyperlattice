use hyperlattice::app;
use hyperlattice::clipboard;
use hyperlattice::testing::booted;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use sha2::{Digest, Sha256};
use std::io::Read;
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
    let mut text = "abcdefghij ".repeat(size / 11 + 1);
    text.truncate(size);
    let expected_hash = verify.then(|| Sha256::digest(text.as_bytes()));
    let paste_start = Instant::now();
    let effects = app::update(&mut state, app::Action::Paste(text));
    let mut stored = None;
    let temp = tempfile::tempdir().unwrap();
    for effect in effects {
        if let app::Effect::StorePaste { session, text } = effect {
            let path = clipboard::store_paste(temp.path(), &text).unwrap();
            app::update(
                &mut state,
                app::Action::PasteStored {
                    session,
                    path: path.clone(),
                },
            );
            stored = Some((session, path));
        }
    }
    let paste_ms = paste_start.elapsed().as_secs_f64() * 1000.0;
    let equivalent = if verify {
        let content_matches = stored
            .as_ref()
            .is_some_and(|(_, path)| Some(file_hash(path)) == expected_hash);
        let submitted_attachment = stored.as_ref().is_some_and(|(_, path)| {
            app::update(
                &mut state,
                app::Action::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            )
            .iter()
            .any(|effect| {
                matches!(
                    effect,
                    app::Effect::Engine(hl_core::EngineCommand::Prompt { attachments, .. })
                        if attachments == &vec![hl_core::Attachment::File(path.clone())]
                )
            })
        });
        content_matches && submitted_attachment
    } else {
        false
    };
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    terminal.draw(|frame| app::view(&state, frame)).unwrap();
    let start = Instant::now();
    for _ in 0..frames {
        terminal.draw(|frame| app::view(&state, frame)).unwrap();
    }
    let render_ms = start.elapsed().as_secs_f64() * 1000.0 / frames as f64;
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

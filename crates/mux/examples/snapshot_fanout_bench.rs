use bytes::Bytes;
use hl_mux::model::{PaneId, PaneStatus, Rect};
use hl_mux::render::{Snapshot, SnapshotPane, encode_snapshot};
use std::hint::black_box;
use std::time::Instant;

fn snapshot(cols: u16, rows: u16) -> Snapshot {
    let row = Bytes::from(vec![b'x'; cols as usize]);
    Snapshot {
        revision: 1,
        cols,
        rows,
        session_label: "fanout".into(),
        window_label: "main".into(),
        panes: (0..8)
            .map(|index| SnapshotPane {
                id: PaneId::new(),
                rect: Rect {
                    x: (index % 2) * cols,
                    y: (index / 2) * rows,
                    cols,
                    rows,
                },
                focused: index == 0,
                status: PaneStatus::Running,
                cursor_row: 0,
                cursor_col: 0,
                cursor_visible: true,
                input_locked: false,
                rows: (0..rows).map(|_| row.clone()).collect(),
            })
            .collect(),
    }
}

fn main() {
    let clients: usize = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(128);
    let rounds: usize = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(500);
    let snapshot = snapshot(80, 24);
    let encoded_len = encode_snapshot(&snapshot).len();

    let start = Instant::now();
    let mut checksum = 0usize;
    for _ in 0..rounds {
        let mut frames = Vec::with_capacity(clients);
        for _ in 0..clients {
            let built = black_box(&snapshot).clone();
            frames.push(encode_snapshot(black_box(&built)));
        }
        checksum = checksum.wrapping_add(frames.len());
        black_box(frames);
    }
    let uncached = start.elapsed() / rounds as u32;
    let uncached_bytes = encoded_len * clients;

    let start = Instant::now();
    for _ in 0..rounds {
        let shared = encode_snapshot(black_box(&snapshot));
        let mut frames = Vec::with_capacity(clients);
        for _ in 0..clients {
            frames.push(shared.clone());
        }
        checksum = checksum.wrapping_add(frames.len());
        black_box(frames);
    }
    let cached = start.elapsed() / rounds as u32;
    let cached_bytes = encoded_len;

    println!(
        "clients={clients} rounds={rounds}\nfanout uncached={uncached:?} shared-cache={cached:?} speedup={:.1}x\nfanout frame-memory uncached={uncached_bytes}B shared-cache={cached_bytes}B reduction={:.1}x\nencoded-frame={encoded_len}B checksum={checksum}",
        uncached.as_secs_f64() / cached.as_secs_f64().max(1e-9),
        uncached_bytes as f64 / cached_bytes as f64,
    );
}

use bytes::Bytes;
use hl_mux::model::{PaneStatus, Rect};
use hl_mux::render::{Snapshot, SnapshotPane, encode_snapshot, encode_snapshot_delta};
use std::hint::black_box;
use std::time::Instant;

fn fixture(revision: u64, changed: u8) -> Snapshot {
    let mut panes = Vec::new();
    for pane_index in 0..4 {
        let mut rows = Vec::new();
        for row_index in 0..24 {
            let mut row = vec![b'x'; 1024];
            row[0] = pane_index as u8;
            row[1] = row_index as u8;
            if pane_index == 0 && row_index == 3 {
                row[2] = changed;
            }
            rows.push(Bytes::from(row));
        }
        panes.push(SnapshotPane {
            id: format!("pane:{pane_index}").parse().unwrap(),
            rect: Rect {
                x: 0,
                y: (pane_index * 24) as u16,
                cols: 80,
                rows: 24,
            },
            focused: pane_index == 0,
            status: PaneStatus::Running,
            cursor_row: 3,
            cursor_col: 4,
            cursor_visible: true,
            input_locked: false,
            row_revision: revision,
            rows,
        });
    }
    Snapshot {
        revision,
        cols: 80,
        rows: 96,
        session_label: "bench".into(),
        window_label: "main".into(),
        panes,
    }
}

fn main() {
    let base = fixture(1, b'a');
    let next = fixture(2, b'b');
    let iterations = 2_000;

    let start = Instant::now();
    for _ in 0..iterations {
        black_box(encode_snapshot(black_box(&next)));
    }
    let full_ns = start.elapsed().as_nanos() as f64 / iterations as f64;
    let full_bytes = encode_snapshot(&next).len() as f64;

    let start = Instant::now();
    for _ in 0..iterations {
        black_box(encode_snapshot_delta(black_box(&base), black_box(&next)));
    }
    let delta_ns = start.elapsed().as_nanos() as f64 / iterations as f64;
    let delta_bytes = encode_snapshot_delta(&base, &next).unwrap().len() as f64;

    let mut metadata_next = next.clone();
    for pane in &mut metadata_next.panes {
        pane.row_revision = base.panes[0].row_revision;
    }
    metadata_next.panes[0].cursor_col = 9;
    let start = Instant::now();
    for _ in 0..iterations {
        black_box(encode_snapshot_delta(
            black_box(&base),
            black_box(&metadata_next),
        ));
    }
    let metadata_ns = start.elapsed().as_nanos() as f64 / iterations as f64;
    let metadata_bytes = encode_snapshot_delta(&base, &metadata_next).unwrap().len() as f64;

    println!(
        "snapshot_delta: full_ns={full_ns:.1} delta_ns={delta_ns:.1} speedup={:.1}x full_bytes={full_bytes:.0} delta_bytes={delta_bytes:.0} payload_and_copy_reduction={:.1}x metadata_ns={metadata_ns:.1} metadata_speedup={:.1}x metadata_bytes={metadata_bytes:.0} metadata_payload_reduction={:.1}x",
        full_ns / delta_ns,
        full_bytes / delta_bytes,
        full_ns / metadata_ns,
        full_bytes / metadata_bytes,
    );
}

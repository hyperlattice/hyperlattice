use stats_alloc::{INSTRUMENTED_SYSTEM, Region};
use std::hint::black_box;
use std::time::Instant;
use xxhash_rust::xxh64::xxh64;

#[global_allocator]
static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> = &INSTRUMENTED_SYSTEM;

#[derive(Clone, Copy, Default)]
struct Measurement {
    nanoseconds: f64,
    bytes_allocated: f64,
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_unstable_by(|left, right| left.total_cmp(right));
    values[values.len() / 2]
}

fn measure(mut operation: impl FnMut() -> u64) -> Measurement {
    black_box(operation());
    let mut time_samples = Vec::new();
    let mut byte_samples = Vec::new();
    for _ in 0..5 {
        let mut nanoseconds = 0.0;
        let mut bytes = 0.0;
        for _ in 0..7 {
            let region = Region::new(GLOBAL);
            let started = Instant::now();
            black_box(operation());
            nanoseconds += started.elapsed().as_nanos() as f64;
            bytes += region.change().bytes_allocated as f64;
        }
        time_samples.push(nanoseconds / 7.0);
        byte_samples.push(bytes / 7.0);
    }
    Measurement {
        nanoseconds: median(&mut time_samples),
        bytes_allocated: median(&mut byte_samples),
    }
}

fn row_hash(row: &str) -> u64 {
    xxh64(row.trim_end().as_bytes(), 0)
}

fn parser(rows: u16, cols: u16, scrollback: usize, unicode: bool) -> vt100::Parser {
    let mut parser = vt100::Parser::new(rows, cols, scrollback);
    let total = scrollback + usize::from(rows) + 17;
    let mut bytes = Vec::new();
    for line in 0..total {
        if unicode {
            bytes.extend_from_slice(
                format!(
                    "\x1b[3{}mworker-{:04} αβγ  {}{} │
",
                    line % 8,
                    line,
                    "x".repeat(line % 29),
                    "é".repeat(line % 5)
                )
                .as_bytes(),
            );
        } else {
            bytes.extend_from_slice(
                format!(
                    "\x1b[3{}mworker-{:04} build chunk {} │
",
                    line % 8,
                    line,
                    "x".repeat(line % 37)
                )
                .as_bytes(),
            );
        }
        if line + 1 != total {
            bytes.extend_from_slice(
                b"\
",
            );
        }
    }
    parser.process(&bytes);
    parser
}

fn scan_rows(screen: &vt100::Screen, cols: u16) -> u64 {
    let mut rows: Vec<u64> = screen
        .scrollback_rows_detailed(0, cols)
        .map(|(row, _)| row_hash(&row))
        .collect();
    rows.extend(screen.rows(0, cols).map(|row| row_hash(&row)));
    rows.iter().copied().fold(0, u64::wrapping_add)
}

fn scan_folded(screen: &vt100::Screen, cols: u16) -> u64 {
    let mut window = std::collections::VecDeque::with_capacity(8);
    let mut checksum = 0u64;
    let mut scan_row = |row: &str| {
        if window.len() == 8 {
            window.pop_front();
        }
        let hash = row_hash(row);
        window.push_back(hash);
        checksum = checksum.wrapping_add(hash.rotate_left(window.len() as u32));
    };
    screen.fold_scrollback_rows(0, cols, (), |(), row| scan_row(row));
    screen.fold_rows(0, cols, (), |(), row| scan_row(row));
    checksum
}

fn run(rows: u16, cols: u16, scrollback: usize, unicode: bool) {
    let parser = parser(rows, cols, scrollback, unicode);
    let screen = parser.screen();
    black_box((scan_rows(screen, cols), scan_folded(screen, cols)));
    // Alternate measurement order so cache warmth does not systematically
    // advantage either implementation.
    let row_first = measure(|| scan_rows(screen, cols));
    let folded_first = measure(|| scan_folded(screen, cols));
    let folded_second = measure(|| scan_folded(screen, cols));
    let row_second = measure(|| scan_rows(screen, cols));
    let rows_time = (row_first.nanoseconds + row_second.nanoseconds) / 2.0;
    let folded_time = (folded_first.nanoseconds + folded_second.nanoseconds) / 2.0;
    let rows_bytes = (row_first.bytes_allocated + row_second.bytes_allocated) / 2.0;
    let folded_bytes = (folded_first.bytes_allocated + folded_second.bytes_allocated) / 2.0;
    println!(
        "rows={rows} cols={cols} scrollback={scrollback} unicode={unicode} scan_ns={rows_time:.0} folded_ns={folded_time:.0} speedup={:.2}x scan_allocated_bytes={rows_bytes:.0} folded_allocated_bytes={folded_bytes:.0} allocation_reduction={:.2}x",
        rows_time / folded_time,
        rows_bytes / folded_bytes.max(1.0),
    );
}

fn main() {
    let rounds = std::env::args()
        .nth(1)
        .and_then(|rounds| rounds.parse().ok())
        .unwrap_or(1);
    for _ in 0..rounds {
        run(24, 100, 300, false);
        run(24, 100, 2_000, false);
        run(30, 160, 2_000, true);
    }
}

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

#[derive(Clone, Copy)]
enum OutputProfile {
    Ascii,
    Unicode,
    Repetitive,
}

fn parser(rows: u16, cols: u16, scrollback: usize, profile: OutputProfile) -> vt100::Parser {
    let mut parser = vt100::Parser::new(rows, cols, scrollback);
    let total = scrollback + usize::from(rows) + 17;
    let mut bytes = Vec::new();
    for line in 0..total {
        match profile {
            OutputProfile::Unicode => bytes.extend_from_slice(
                format!(
                    "\x1b[3{}mworker-{:04} αβγ  {}{} │\n",
                    line % 8,
                    line,
                    "x".repeat(line % 29),
                    "é".repeat(line % 5)
                )
                .as_bytes(),
            ),
            OutputProfile::Ascii => bytes.extend_from_slice(
                format!(
                    "\x1b[3{}mworker-{:04} build chunk {} │\n",
                    line % 8,
                    line,
                    "x".repeat(line % 37)
                )
                .as_bytes(),
            ),
            OutputProfile::Repetitive => {
                if line % 11 == 0 {
                    bytes.extend_from_slice(b"\n");
                } else {
                    bytes.extend_from_slice(
                        format!(
                            "repeated-worker-{} batch {}\n",
                            line % 7,
                            "x".repeat((line % 3) * 9)
                        )
                        .as_bytes(),
                    );
                }
            }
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

fn viewport_anchor_at(screen: &mut vt100::Screen, offset: usize, cols: u16) -> Vec<u64> {
    let original = screen.scrollback();
    screen.set_scrollback(offset);
    let anchor = screen
        .rows(0, cols)
        .take(8)
        .map(|row| row_hash(&row))
        .collect();
    screen.set_scrollback(original);
    anchor
}

fn generation_restore_checksum(
    screen: &mut vt100::Screen,
    cols: u16,
    saved_generation: u64,
    saved_offset: usize,
    anchor: &[u64],
) -> u64 {
    let current_generation = screen.scrollback_generation();
    if current_generation < saved_generation {
        return 0;
    }
    let archived = usize::try_from(current_generation - saved_generation).unwrap_or(usize::MAX);
    let offset = saved_offset.saturating_add(archived);
    if offset > screen.scrollback_rows() {
        return offset as u64;
    }
    let original = screen.scrollback();
    screen.set_scrollback(offset);
    let mut index = 0;
    let mut matches = true;
    screen.fold_rows_limited(0, cols, anchor.len(), (), |(), row| {
        matches &= row_hash(row) == anchor[index];
        index += 1;
    });
    screen.set_scrollback(original);
    if matches && index == anchor.len() {
        offset as u64
    } else {
        0
    }
}

fn allocation_reduction(before: f64, after: f64) -> String {
    if after == 0.0 {
        "unbounded".into()
    } else {
        format!("{:.2}x", before / after)
    }
}

struct BenchCase<'a> {
    rows: u16,
    cols: u16,
    scrollback: usize,
    profile_name: &'a str,
    position: usize,
    evicted: bool,
}

fn report_measurement(
    case: &BenchCase<'_>,
    parser: &mut vt100::Parser,
    saved_generation: u64,
    anchor: &[u64],
) {
    let BenchCase {
        rows,
        cols,
        scrollback,
        profile_name,
        position,
        evicted,
    } = *case;
    // Alternate measurement order so cache warmth does not systematically
    // advantage either implementation.
    let (row_first, folded_first) = {
        let screen = parser.screen();
        black_box((scan_rows(screen, cols), scan_folded(screen, cols)));
        (
            measure(|| scan_rows(screen, cols)),
            measure(|| scan_folded(screen, cols)),
        )
    };
    let generation_first = measure(|| {
        generation_restore_checksum(
            parser.screen_mut(),
            cols,
            saved_generation,
            position,
            anchor,
        )
    });
    let generation_second = measure(|| {
        generation_restore_checksum(
            parser.screen_mut(),
            cols,
            saved_generation,
            position,
            anchor,
        )
    });
    let (folded_second, row_second) = {
        let screen = parser.screen();
        (
            measure(|| scan_folded(screen, cols)),
            measure(|| scan_rows(screen, cols)),
        )
    };
    let rows_time = (row_first.nanoseconds + row_second.nanoseconds) / 2.0;
    let folded_time = (folded_first.nanoseconds + folded_second.nanoseconds) / 2.0;
    let generation_time = (generation_first.nanoseconds + generation_second.nanoseconds) / 2.0;
    let rows_bytes = (row_first.bytes_allocated + row_second.bytes_allocated) / 2.0;
    let folded_bytes = (folded_first.bytes_allocated + folded_second.bytes_allocated) / 2.0;
    let generation_bytes =
        (generation_first.bytes_allocated + generation_second.bytes_allocated) / 2.0;
    println!(
        "rows={rows} cols={cols} scrollback={scrollback} profile={profile_name} position={position} evicted={evicted} scan_ns={rows_time:.0} folded_ns={folded_time:.0} generation_ns={generation_time:.0} scan_speedup={:.2}x folded_speedup={:.2}x scan_allocated_bytes={rows_bytes:.0} folded_allocated_bytes={folded_bytes:.0} generation_allocated_bytes={generation_bytes:.0} scan_allocation_reduction={} folded_allocation_reduction={}",
        rows_time / generation_time.max(1.0),
        folded_time / generation_time.max(1.0),
        allocation_reduction(rows_bytes, generation_bytes),
        allocation_reduction(folded_bytes, generation_bytes),
    );
}

fn detached_output(position_index: usize, detached_rows: usize) -> Vec<u8> {
    let mut detached = Vec::new();
    for line in 0..detached_rows {
        detached.extend_from_slice(format!("detached-{position_index}-{line}\r\n").as_bytes());
    }
    detached
}

fn run(rows: u16, cols: u16, scrollback: usize, profile: OutputProfile, profile_name: &str) {
    let mut parser = parser(rows, cols, scrollback, profile);
    let scrollback_rows = parser.screen().scrollback_rows();
    for (position_index, position) in [1, scrollback_rows / 4, scrollback_rows / 2]
        .into_iter()
        .enumerate()
    {
        let detached_rows = 3 + position_index * 8;
        let anchor = viewport_anchor_at(parser.screen_mut(), position, cols);
        let saved_generation = parser.screen().scrollback_generation();
        assert!(!anchor.is_empty());
        parser.process(&detached_output(position_index, detached_rows));
        assert!(parser.screen().scrollback_generation() > saved_generation);
        assert_ne!(
            generation_restore_checksum(
                parser.screen_mut(),
                cols,
                saved_generation,
                position,
                &anchor
            ),
            0
        );
        report_measurement(
            &BenchCase {
                rows,
                cols,
                scrollback,
                profile_name,
                position,
                evicted: false,
            },
            &mut parser,
            saved_generation,
            &anchor,
        );
    }

    let position = scrollback_rows.saturating_sub(1);
    let anchor = viewport_anchor_at(parser.screen_mut(), position, cols);
    let saved_generation = parser.screen().scrollback_generation();
    assert!(!anchor.is_empty());
    parser.process(&detached_output(99, 4));
    let archived = parser.screen().scrollback_generation() - saved_generation;
    assert!(position + usize::try_from(archived).unwrap_or(usize::MAX) > scrollback_rows);
    assert_ne!(
        generation_restore_checksum(
            parser.screen_mut(),
            cols,
            saved_generation,
            position,
            &anchor
        ),
        0
    );
    report_measurement(
        &BenchCase {
            rows,
            cols,
            scrollback,
            profile_name,
            position,
            evicted: true,
        },
        &mut parser,
        saved_generation,
        &anchor,
    );
}

fn main() {
    let rounds = std::env::args()
        .nth(1)
        .and_then(|rounds| rounds.parse().ok())
        .unwrap_or(1);
    for _ in 0..rounds {
        run(24, 100, 300, OutputProfile::Ascii, "ascii");
        run(24, 100, 2_000, OutputProfile::Ascii, "ascii");
        run(30, 160, 2_000, OutputProfile::Unicode, "unicode");
        run(24, 100, 2_000, OutputProfile::Repetitive, "repetitive");
    }
}

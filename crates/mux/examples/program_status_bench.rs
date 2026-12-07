use hl_mux::program_status::ProgramStatusBook;
use hl_mux::program_status::{ProgramStatusOsc, ProgramStatusUpdate, parse_terminal_status_osc};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use std::alloc::System;
use std::hint::black_box;
use std::time::Instant;

#[global_allocator]
static GLOBAL_ALLOCATOR: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

struct Measurement {
    avg_ns: f64,
    payload_bytes: usize,
    allocated_bytes_per_update: usize,
}

fn measure(mut iterations: usize, mut operation: impl FnMut() -> usize) -> Measurement {
    iterations = iterations.max(1);
    let mut payload_bytes = black_box(&mut operation)();
    let mut allocated_bytes = 0_u128;
    let started = Instant::now();
    for _ in 0..iterations {
        let region = Region::new(GLOBAL_ALLOCATOR);
        payload_bytes = black_box(&mut operation)();
        allocated_bytes += u128::try_from(region.change().bytes_allocated).unwrap_or(0);
    }
    let elapsed = started.elapsed();
    Measurement {
        avg_ns: elapsed.as_nanos() as f64 / iterations as f64,
        payload_bytes,
        allocated_bytes_per_update: (allocated_bytes / iterations as u128) as usize,
    }
}

fn print_comparison(name: &str, measurement: &Measurement, baseline: Option<&Measurement>) {
    let speedup = baseline.map_or(1.0, |baseline| baseline.avg_ns / measurement.avg_ns);
    let payload_reduction = baseline.map_or(1.0, |baseline| {
        baseline.payload_bytes as f64 / measurement.payload_bytes.max(1) as f64
    });
    let allocation_reduction = baseline.map_or(1.0, |baseline| {
        baseline.allocated_bytes_per_update as f64
            / measurement.allocated_bytes_per_update.max(1) as f64
    });
    println!(
        "{name}: avg_ns={:.1} payload_bytes={} allocated_bytes_per_update={} speedup={:.1}x payload_reduction={:.1}x allocation_reduction={:.1}x",
        measurement.avg_ns,
        measurement.payload_bytes,
        measurement.allocated_bytes_per_update,
        speedup,
        payload_reduction,
        allocation_reduction
    );
}

fn scrape_status(screen: &vt100::Screen) -> usize {
    let scraped = hl_mux::render::capture_text(screen, false, false);
    let normalized = scraped.to_lowercase();
    for marker in [
        "waiting for approval",
        "permission required",
        "error:",
        "running",
        "done",
        "idle",
    ] {
        if normalized.contains(marker) {
            return scraped.len();
        }
    }
    scraped.len()
}

fn main() {
    let rows: usize = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(48);
    let cols: usize = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(160);
    let iterations: usize = std::env::args()
        .nth(3)
        .and_then(|value| value.parse().ok())
        .unwrap_or(10_000);
    println!("workload: rows={rows} cols={cols} iterations={iterations}");

    let mut parser = vt100::Parser::new(rows as u16, cols as u16, 0);
    let marker = "running";
    let width = cols.saturating_sub(marker.len() + 2).max(1);
    let dense_row = "x".repeat(width);
    let mut terminal_input = String::new();
    for _ in 0..rows.saturating_sub(1) {
        terminal_input.push_str(&dense_row);
        terminal_input.push('\n');
    }
    terminal_input.push_str(&dense_row);
    terminal_input.push_str(marker);
    parser.process(terminal_input.as_bytes());
    let scrape = measure(iterations, || scrape_status(black_box(parser.screen())));
    print_comparison("screen_scrape_per_update", &scrape, None);

    let bodies: [&[u8]; 2] = [b"state=working:progress=41", b"state=working:progress=42"];
    let mut body_index = 0_usize;
    let parse_only = measure(iterations, || {
        let body = bodies[body_index % 2];
        body_index = body_index.wrapping_add(1);
        let params: [&[u8]; 2] = [b"7501", body];
        black_box(parse_terminal_status_osc(black_box(&params)));
        body.len() + 8
    });
    print_comparison("osc_7501_parse_only", &parse_only, Some(&scrape));

    let mut book = ProgramStatusBook::default();
    let mut applied_once = false;
    let apply_only = measure(iterations, || {
        if !applied_once {
            let params: [&[u8]; 2] = [b"7501", bodies[0]];
            let Some(ProgramStatusOsc::Update(update)) = parse_terminal_status_osc(&params) else {
                panic!("status report did not parse");
            };
            book.apply(update);
            applied_once = true;
        }
        black_box(book.active());
        bodies[0].len()
    });
    print_comparison("osc_7501_active_read", &apply_only, Some(&scrape));

    let direct = measure(iterations, || {
        let body = bodies[body_index % 2];
        body_index = body_index.wrapping_add(1);
        let params: [&[u8]; 2] = [b"7501", body];
        let Some(ProgramStatusOsc::Update(update)) = parse_terminal_status_osc(black_box(&params))
        else {
            panic!("status report did not parse");
        };
        debug_assert!(matches!(update, ProgramStatusUpdate::Report(_)));
        black_box(book.apply(update));
        body.len() + 8
    });
    print_comparison("osc_7501_per_update", &direct, Some(&scrape));
}

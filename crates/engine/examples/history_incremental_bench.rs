use hl_core::HistoryCursor;
use hl_engine::history::{
    Source, ensure_history_tail_page, load, load_cached_forward_page, load_cached_page,
    load_cached_range_page, load_complete,
};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region};
use std::fmt::Write as _;
use std::fs;
use std::time::Instant;

#[global_allocator]
static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> = &INSTRUMENTED_SYSTEM;

fn turn(index: usize, text: &str) -> String {
    let mut out = String::new();
    writeln!(
        out,
        "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"question {index}\"}}]}}}}"
    )
    .unwrap();
    writeln!(
        out,
        "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"{text}\"}}]}}}}"
    )
    .unwrap();
    writeln!(
        out,
        "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"function_call\",\"call_id\":\"call-{index}\",\"name\":\"shell\",\"arguments\":\"{{\\\"command\\\":\\\"test\\\"}}\"}}}}"
    )
    .unwrap();
    writeln!(
        out,
        "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"function_call_output\",\"call_id\":\"call-{index}\",\"output\":\"{text}\"}}}}"
    )
    .unwrap();
    out
}

fn large_tool_input_source(path: &std::path::Path, turns: usize) {
    let payload = "x".repeat(8192);
    let mut source = String::new();
    for index in 0..turns {
        writeln!(
            source,
            "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"local_shell_call\",\"call_id\":\"large-{index}\",\"action\":{{\"type\":\"exec\",\"command\":[\"tool\",\"{index}\"],\"payload\":\"{payload}\"}}}}}}"
        )
        .unwrap();
        writeln!(
            source,
            "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"function_call_output\",\"call_id\":\"large-{index}\",\"output\":\"ok\"}}}}"
        )
        .unwrap();
    }
    fs::write(path, source).unwrap();
}

fn peak_rss_kib() -> u64 {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status.lines().find_map(|line| {
                line.strip_prefix("VmHWM:")?
                    .split_whitespace()
                    .next()?
                    .parse()
                    .ok()
            })
        })
        .unwrap_or(0)
}

fn main() {
    let turns = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(4_000);
    let rounds = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(5);
    let catchup_turns = std::env::args()
        .nth(3)
        .and_then(|value| value.parse().ok())
        .unwrap_or(100);
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("incremental-rollout.jsonl");
    let cache = root.path().join("cache");
    let text = "answer `.repeat` output ".repeat(180);
    let mut initial = String::new();
    for index in 0..turns {
        initial.push_str(&turn(index, &text));
    }
    fs::write(&path, &initial).unwrap();
    drop(initial);
    let source = Source::Codex(path.clone());

    let started = Instant::now();
    let region = Region::new(GLOBAL);
    let initial_tail = load(&source).unwrap();
    let initial_tail_allocated = region.change().bytes_allocated;
    println!(
        "initial_tail_parse events={} elapsed_ms={:.3} allocated_kib={:.1}",
        initial_tail.len(),
        started.elapsed().as_secs_f64() * 1000.0,
        initial_tail_allocated as f64 / 1024.0
    );
    drop(initial_tail);

    let warm_started = Instant::now();
    let warm_region = Region::new(GLOBAL);
    let warm = ensure_history_tail_page(&source, &cache, true)
        .unwrap()
        .unwrap();
    let warm_allocated = warm_region.change().bytes_allocated;
    println!(
        "cold_journal_warm events={} elapsed_ms={:.3} allocated_mib={:.2} peak_rss_mib={:.1}",
        warm.events.len(),
        warm_started.elapsed().as_secs_f64() * 1000.0,
        warm_allocated as f64 / (1024.0 * 1024.0),
        peak_rss_kib() as f64 / 1024.0
    );
    let started = Instant::now();
    let region = Region::new(GLOBAL);
    let cached_tail = ensure_history_tail_page(&source, &cache, true)
        .unwrap()
        .unwrap();
    let cached_tail_allocated = region.change().bytes_allocated;
    println!(
        "cached_tail events={} base_seq={} elapsed_ms={:.3} allocated_kib={:.1}",
        cached_tail.events.len(),
        cached_tail.base_seq,
        started.elapsed().as_secs_f64() * 1000.0,
        cached_tail_allocated as f64 / 1024.0
    );

    let mut cursor = HistoryCursor {
        seq: warm.next_seq,
        hash: warm.cursor_hash,
    };

    for round in 0..rounds {
        let mut appended = fs::OpenOptions::new().append(true).open(&path).unwrap();
        use std::io::Write as _;
        write!(appended, "{}", turn(turns + round, &text)).unwrap();
        drop(appended);
        let started = Instant::now();
        let region = Region::new(GLOBAL);
        let page = load_cached_page(&source, &cache, true, Some(cursor)).unwrap();
        let allocated = region.change().bytes_allocated;
        println!(
            "round={round} delta_events={} reset={} file_mib={:.1} elapsed_ms={:.3} allocated_kib={:.1} peak_rss_mib={:.1}",
            page.events.len(),
            page.reset,
            fs::metadata(&path).unwrap().len() as f64 / (1024.0 * 1024.0),
            started.elapsed().as_secs_f64() * 1000.0,
            allocated as f64 / 1024.0,
            peak_rss_kib() as f64 / 1024.0
        );
        cursor = HistoryCursor {
            seq: page.next_seq,
            hash: page.cursor_hash,
        };
    }

    let started = Instant::now();
    let region = Region::new(GLOBAL);
    let noop = load_cached_page(&source, &cache, true, Some(cursor)).unwrap();
    let noop_allocated = region.change().bytes_allocated;
    println!(
        "noop_sync delta_events={} elapsed_ms={:.3} allocated_kib={:.1}",
        noop.events.len(),
        started.elapsed().as_secs_f64() * 1000.0,
        noop_allocated as f64 / 1024.0
    );

    let mut catchup = String::new();
    for index in 0..catchup_turns {
        catchup.push_str(&turn(turns + rounds + index, &text));
    }
    let mut appended = fs::OpenOptions::new().append(true).open(&path).unwrap();
    use std::io::Write as _;
    write!(appended, "{catchup}").unwrap();
    drop(appended);
    drop(catchup);
    let started = Instant::now();
    let region = Region::new(GLOBAL);
    let catchup_page = load_cached_forward_page(&source, &cache, true, cursor, 300).unwrap();
    let catchup_allocated = region.change().bytes_allocated;
    println!(
        "catchup events={} has_more={} elapsed_ms={:.3} allocated_mib={:.2}",
        catchup_page.events.len(),
        catchup_page.has_more,
        started.elapsed().as_secs_f64() * 1000.0,
        catchup_allocated as f64 / (1024.0 * 1024.0)
    );
    cursor = HistoryCursor {
        seq: catchup_page.next_seq,
        hash: catchup_page.cursor_hash,
    };

    let started = Instant::now();
    let region = Region::new(GLOBAL);
    let continuation = load_cached_page(&source, &cache, true, Some(cursor)).unwrap();
    let continuation_allocated = region.change().bytes_allocated;
    println!(
        "continuation_sync delta_events={} elapsed_ms={:.3} allocated_kib={:.1}",
        continuation.events.len(),
        started.elapsed().as_secs_f64() * 1000.0,
        continuation_allocated as f64 / 1024.0
    );

    let started = Instant::now();
    let region = Region::new(GLOBAL);
    let backward = load_cached_range_page(
        &source,
        &cache,
        true,
        cursor,
        cursor.seq.saturating_sub(300),
        300,
    )
    .unwrap();
    let backward_allocated = region.change().bytes_allocated;
    println!(
        "backward_chunk events={} base_seq={} elapsed_ms={:.3} allocated_kib={:.1}",
        backward.events.len(),
        backward.base_seq,
        started.elapsed().as_secs_f64() * 1000.0,
        backward_allocated as f64 / 1024.0
    );

    let started = Instant::now();
    let region = Region::new(GLOBAL);
    let full = load_cached_page(&source, &cache, true, None).unwrap();
    let allocated = region.change().bytes_allocated;
    println!(
        "full_reload events={} elapsed_ms={:.3} allocated_mib={:.2} peak_rss_mib={:.1}",
        full.events.len(),
        started.elapsed().as_secs_f64() * 1000.0,
        allocated as f64 / (1024.0 * 1024.0),
        peak_rss_kib() as f64 / 1024.0
    );

    let started = Instant::now();
    let region = Region::new(GLOBAL);
    let source_full = load_complete(&source, true).unwrap();
    let allocated = region.change().bytes_allocated;
    println!(
        "full_source_parse events={} elapsed_ms={:.3} allocated_mib={:.2} peak_rss_mib={:.1}",
        source_full.len(),
        started.elapsed().as_secs_f64() * 1000.0,
        allocated as f64 / (1024.0 * 1024.0),
        peak_rss_kib() as f64 / 1024.0
    );

    let tool_path = root.path().join("large-tool-inputs.jsonl");
    large_tool_input_source(&tool_path, 1_000);
    let tool_source = Source::Codex(tool_path);
    let started = Instant::now();
    let region = Region::new(GLOBAL);
    let tool_events = load_complete(&tool_source, true).unwrap();
    let tool_allocated = region.change().bytes_allocated;
    println!(
        "large_tool_inputs events={} elapsed_ms={:.3} allocated_mib={:.2}",
        tool_events.len(),
        started.elapsed().as_secs_f64() * 1000.0,
        tool_allocated as f64 / (1024.0 * 1024.0)
    );
}

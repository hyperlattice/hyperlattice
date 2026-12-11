use hl_mux::model::{Event, PaneId, SessionId, WindowId};
use hl_mux::wire::encode_event;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region};
use std::time::Instant;

#[global_allocator]
static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> = &INSTRUMENTED_SYSTEM;

fn kind_matches(kinds: &[String], kind: &str) -> bool {
    kinds.is_empty()
        || kinds.iter().any(|filter| {
            filter
                .strip_suffix('*')
                .is_some_and(|prefix| kind.starts_with(prefix))
                || filter == kind
        })
}

fn id_matches(id: Option<&str>, target: Option<&String>) -> bool {
    target.is_none_or(|target| id.is_some_and(|id| id == target || id.ends_with(target.as_str())))
}

fn main() {
    let iterations: usize = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(10_000);
    let session = SessionId::new();
    let window = WindowId::new();
    let wanted_pane = PaneId::new();
    let other_pane = PaneId::new();
    let kinds = vec!["pane_exited".to_string()];
    let target = Some(wanted_pane.to_string());
    let mut events = Vec::with_capacity(iterations);
    for index in 0..iterations {
        let matching = index % 1000 == 0;
        let mut event = Event::new(if matching {
            "pane_exited"
        } else {
            "pane_title_changed"
        });
        event.session = Some(session.clone());
        event.window = Some(window.clone());
        event.pane = Some(if matching {
            wanted_pane.clone()
        } else {
            other_pane.clone()
        });
        event.data = serde_json::json!({"exit_status": 0, "title": "x".repeat(32)});
        events.push(event);
    }

    let start = Instant::now();
    let mut unfiltered_bytes = 0_usize;
    for event in &events {
        unfiltered_bytes += encode_event(event).unwrap().payload.len() + 5;
    }
    let unfiltered_ns = start.elapsed().as_nanos() as f64;

    let start = Instant::now();
    let mut filtered_bytes = 0_usize;
    for event in &events {
        if kind_matches(&kinds, &event.kind)
            && id_matches(event.pane.as_ref().map(|id| id.as_str()), target.as_ref())
        {
            filtered_bytes += encode_event(event).unwrap().payload.len() + 5;
        }
    }
    let filtered_ns = start.elapsed().as_nanos() as f64;

    let irrelevant = events.last().unwrap();
    let unfiltered_region = Region::new(GLOBAL);
    let start = Instant::now();
    let mut warm_bytes = 0_usize;
    for _ in 0..iterations {
        warm_bytes += std::hint::black_box(encode_event(irrelevant).unwrap().payload.len() + 5);
    }
    let warm_unfiltered_ns = start.elapsed().as_nanos() as f64 / iterations as f64;
    let warm_unfiltered_allocated = unfiltered_region.change().bytes_allocated / iterations;
    let filtered_region = Region::new(GLOBAL);
    let start = Instant::now();
    let mut matched = 0_usize;
    for _ in 0..iterations {
        let kind = std::hint::black_box(irrelevant.kind.as_str());
        let pane = std::hint::black_box(irrelevant.pane.as_ref().map(|id| id.as_str()));
        let target = std::hint::black_box(target.as_ref());
        if kind_matches(std::hint::black_box(&kinds), kind) && id_matches(pane, target) {
            matched += 1;
        }
    }
    let warm_filtered_ns = start.elapsed().as_nanos() as f64 / iterations as f64;
    let warm_filtered_allocated = filtered_region.change().bytes_allocated / iterations;
    assert_eq!(matched, 0);
    assert!(warm_bytes > 0);
    println!(
        "event_filtering: iterations={iterations} unfiltered_ns={unfiltered_ns:.0} filtered_ns={filtered_ns:.0} speedup={:.1}x unfiltered_bytes={unfiltered_bytes} filtered_bytes={filtered_bytes} payload_reduction={:.1}x",
        unfiltered_ns / filtered_ns,
        unfiltered_bytes as f64 / filtered_bytes as f64
    );
    println!(
        "irrelevant_event_cpu: unfiltered_ns={warm_unfiltered_ns:.1} filtered_ns={warm_filtered_ns:.1} speedup={:.1}x unfiltered_allocated_bytes={warm_unfiltered_allocated} filtered_allocated_bytes={warm_filtered_allocated}",
        warm_unfiltered_ns / warm_filtered_ns
    );
}

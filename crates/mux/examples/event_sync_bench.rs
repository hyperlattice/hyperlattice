use hl_mux::journal::{EVENT_JOURNAL_CAPACITY, EventJournal};
use hl_mux::model::{Event, PaneId, SessionId, WindowId};
use hl_mux::wire::{encode_event, encode_event_batch_zstd, encode_event_batch_zstd_with};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region};
use std::hint::black_box;
use std::time::Instant;

#[global_allocator]
static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> = &INSTRUMENTED_SYSTEM;

fn live_bytes(region: &Region<'_, std::alloc::System>) -> usize {
    let stats = region.change();
    stats.bytes_allocated - stats.bytes_deallocated
}

fn event(index: usize, session: &SessionId, window: &WindowId, panes: &[PaneId]) -> Event {
    let mut event = Event::new("pane_activity_changed");
    event.sequence = index as u64 + 1;
    event.session = Some(session.clone());
    event.window = Some(window.clone());
    event.pane = Some(panes[index % panes.len()].clone());
    event.data = serde_json::json!({"text": "x".repeat(96), "sequence": index});
    event
}

fn measure_replay_batches(
    frames: &[hl_mux::wire::Frame],
    batch_events: usize,
    batch_bytes: usize,
    compression_level: i32,
    rounds: u32,
) -> (usize, usize, std::time::Duration) {
    let mut chunks = Vec::new();
    let mut chunk = Vec::new();
    let mut chunk_bytes = 0_usize;
    for frame in frames {
        let frame_bytes = frame.payload.len() + 4;
        if (!chunk.is_empty() && chunk_bytes + frame_bytes > batch_bytes)
            || chunk.len() == batch_events
        {
            chunks.push(std::mem::take(&mut chunk));
            chunk_bytes = 0;
        }
        chunk_bytes += frame_bytes;
        chunk.push(frame.clone());
    }
    if !chunk.is_empty() {
        chunks.push(chunk);
    }
    let start = Instant::now();
    let mut compressed_bytes = 0_usize;
    let mut compressed_frames = 0_usize;
    for _ in 0..rounds {
        compressed_bytes = 0;
        compressed_frames = 0;
        let mut compressor = zstd::bulk::Compressor::new(compression_level).unwrap();
        for chunk in black_box(&chunks) {
            let compressed =
                encode_event_batch_zstd_with(&mut compressor, black_box(chunk)).unwrap();
            compressed_frames += 1;
            compressed_bytes += compressed.payload.len() + 5;
            black_box(compressed);
        }
    }
    (
        compressed_frames,
        compressed_bytes,
        start.elapsed() / rounds,
    )
}

fn main() {
    let retained = EVENT_JOURNAL_CAPACITY;
    let total_events = retained * 100;
    let replay_events = 10_usize;
    let rounds = 1_000_usize;

    let session = SessionId::new();
    let window = WindowId::new();
    let panes: Vec<PaneId> = (0..8).map(|_| PaneId::new()).collect();
    let unbounded_live = {
        let region = Region::new(GLOBAL);
        let mut entries = Vec::with_capacity(total_events);
        for index in 0..total_events {
            entries.push(event(index, &session, &window, &panes));
        }
        black_box(&entries);
        live_bytes(&region)
    };

    let journal_region = Region::new(GLOBAL);
    let mut journal = EventJournal::in_memory();
    let publish_start = Instant::now();
    for index in 0..total_events {
        journal
            .publish(event(index, &session, &window, &panes))
            .unwrap();
    }
    let publish_time = publish_start.elapsed();
    let bounded_live = live_bytes(&journal_region);

    let durable_directory = tempfile::tempdir().unwrap();
    let durable_path = durable_directory.path().join("events.jsonl");
    let durable_start = Instant::now();
    let mut durable_journal = EventJournal::open(&durable_path);
    for index in 0..total_events {
        durable_journal
            .publish(event(index, &session, &window, &panes))
            .unwrap();
    }
    let durable_publish_time = durable_start.elapsed();
    black_box(&durable_journal);

    let unique_sessions: Vec<SessionId> = (0..retained).map(|_| SessionId::new()).collect();
    let unique_windows: Vec<WindowId> = (0..retained).map(|_| WindowId::new()).collect();
    let unique_panes: Vec<PaneId> = (0..retained).map(|_| PaneId::new()).collect();
    let unique_start = Instant::now();
    let mut unique_journal = EventJournal::in_memory();
    for index in 0..total_events {
        let offset = index % retained;
        unique_journal
            .publish(event(
                index,
                &unique_sessions[offset],
                &unique_windows[offset],
                std::slice::from_ref(&unique_panes[offset]),
            ))
            .unwrap();
    }
    let unique_publish_time = unique_start.elapsed();
    black_box(&unique_journal);
    let latest = journal.latest_sequence();
    let cursor = latest - replay_events as u64;

    let full_history: Vec<Event> = (total_events - retained..total_events)
        .map(|index| event(index, &session, &window, &panes))
        .collect();

    let start = Instant::now();
    let mut full_bytes = 0_usize;
    for _ in 0..rounds {
        full_bytes = 0;
        for event in black_box(&full_history) {
            full_bytes += encode_event(black_box(event)).unwrap().payload.len();
        }
    }
    let full_time = start.elapsed() / rounds as u32;

    let start = Instant::now();
    let mut delta_bytes = 0_usize;
    let mut delta_count = 0_usize;
    for _ in 0..rounds {
        let sync = journal.sync_after(black_box(cursor));
        delta_count = sync.entries.len();
        delta_bytes = sync
            .entries
            .iter()
            .map(|entry| entry.frame.payload.len())
            .sum();
        black_box(sync);
    }
    let delta_time = start.elapsed() / rounds as u32;
    assert_eq!(delta_count, replay_events);

    let compressed_delta = encode_event_batch_zstd(
        &journal
            .sync_after(cursor)
            .entries
            .iter()
            .map(|entry| entry.frame.clone())
            .collect::<Vec<_>>(),
    )
    .unwrap();
    println!(
        "event_sync_replay: retained={retained} replayed={delta_count} full={full_time:?} delta={delta_time:?} speedup={:.1}x full_bytes={full_bytes} delta_bytes={delta_bytes} compressed_delta_bytes={} payload_reduction={:.1}x compressed_payload_reduction={:.1}x",
        full_time.as_secs_f64() / delta_time.as_secs_f64(),
        compressed_delta.payload.len() + 5,
        full_bytes as f64 / delta_bytes as f64,
        full_bytes as f64 / (compressed_delta.payload.len() + 5) as f64,
    );
    println!(
        "event_journal_memory: events={total_events} unbounded_live={unbounded_live}B bounded_live={bounded_live}B reduction={:.1}x retained_events={} retained_bytes={}B",
        unbounded_live as f64 / bounded_live as f64,
        journal.retained_events(),
        journal.retained_bytes(),
    );

    let batch_events = 64_u64;
    let batch_sync = journal.sync_after(latest - batch_events);
    let frames: Vec<_> = batch_sync
        .entries
        .iter()
        .map(|entry| entry.frame.clone())
        .collect();
    let raw_batch_bytes: usize = frames.iter().map(|frame| frame.payload.len() + 5).sum();
    let compress_start = Instant::now();
    let compress_rounds = 1_000_u32;
    let mut compressed = encode_event_batch_zstd(&frames).unwrap();
    for _ in 0..compress_rounds {
        compressed = encode_event_batch_zstd(black_box(&frames)).unwrap();
        black_box(&compressed);
    }
    let compress_time = compress_start.elapsed() / compress_rounds;
    let mut compressor = zstd::bulk::Compressor::new(1).unwrap();
    let reused_start = Instant::now();
    for _ in 0..compress_rounds {
        compressed = encode_event_batch_zstd_with(&mut compressor, black_box(&frames)).unwrap();
        black_box(&compressed);
    }
    let reused_compress_time = reused_start.elapsed() / compress_rounds;
    println!(
        "event_journal_publish: events={total_events} total={publish_time:?} per_event={:?} throughput={:.0}/s",
        publish_time / total_events as u32,
        total_events as f64 / publish_time.as_secs_f64(),
    );
    println!(
        "event_journal_durable_publish: events={total_events} total={durable_publish_time:?} per_event={:?} throughput={:.0}/s",
        durable_publish_time / total_events as u32,
        total_events as f64 / durable_publish_time.as_secs_f64(),
    );
    println!(
        "event_journal_unique_publish: events={total_events} total={unique_publish_time:?} per_event={:?} throughput={:.0}/s",
        unique_publish_time / total_events as u32,
        total_events as f64 / unique_publish_time.as_secs_f64(),
    );
    println!(
        "event_batch_zstd: events={} raw_bytes={raw_batch_bytes} compressed_bytes={} payload_reduction={:.1}x encode={compress_time:?} reused_encode={reused_compress_time:?}",
        frames.len(),
        compressed.payload.len() + 5,
        raw_batch_bytes as f64 / (compressed.payload.len() + 5) as f64,
    );

    let replay_frames: Vec<_> = journal
        .sync_after(0)
        .entries
        .iter()
        .map(|entry| entry.frame.clone())
        .collect();
    let replay_raw_bytes: usize = replay_frames
        .iter()
        .map(|frame| frame.payload.len() + 5)
        .sum();
    for (events, bytes) in [
        (64_usize, 64 * 1024_usize),
        (128, 128 * 1024),
        (256, 256 * 1024),
        (512, 512 * 1024),
        (1024, 1024 * 1024),
    ] {
        let (compressed_frames, compressed_bytes, encode_time) =
            measure_replay_batches(&replay_frames, events, bytes, 1, 100);
        println!(
            "event_replay_batching: events={events} byte_cap={bytes} frames={compressed_frames} raw_bytes={replay_raw_bytes} compressed_bytes={compressed_bytes} payload_reduction={:.1}x encode={encode_time:?}",
            replay_raw_bytes as f64 / compressed_bytes as f64,
        );
    }
    for level in [-5, -3, -1, 1, 3] {
        let (compressed_frames, compressed_bytes, encode_time) =
            measure_replay_batches(&replay_frames, 256, 256 * 1024, level, 100);
        println!(
            "event_replay_zstd_level: level={level} frames={compressed_frames} compressed_bytes={compressed_bytes} payload_reduction={:.1}x encode={encode_time:?}",
            replay_raw_bytes as f64 / compressed_bytes as f64,
        );
    }
}

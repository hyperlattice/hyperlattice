use hl_core::{
    Attachment, EngineCommand, EngineEvent, SessionId, Snapshot, TurnQueueChange, TurnQueueEntry,
    TurnQueueId, TurnQueueKind, apply_turn_queue_changes,
};
use hl_engine::EngineHandle;
use hl_engine::remote::{RemoteClientOptions, connect_remote, serve_remote_engine};
use serde::Serialize;
use stats_alloc::{INSTRUMENTED_SYSTEM, Stats};
use std::hint::black_box;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

#[global_allocator]
static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> = &INSTRUMENTED_SYSTEM;

#[derive(Serialize)]
enum ServerEventFrameRef<'a> {
    #[allow(dead_code)]
    HelloOk,
    Event {
        seq: u64,
        event: &'a EngineEvent,
    },
}

// Mirrors the private remote frame encoder so byte measurements include the same per-frame
// compression decisions and four-byte frame header as real client traffic.
fn encoded_event_frame_len(event: &EngineEvent) -> usize {
    const FRAME_COMPRESSED_ZSTD_THRESHOLD: usize = 4096;
    const FRAME_COMPRESSED_LZ4_THRESHOLD: usize = 256;
    let payload = bincode::serialize(&ServerEventFrameRef::Event { seq: 0, event }).unwrap();
    let compressed_len = if payload.len() >= FRAME_COMPRESSED_ZSTD_THRESHOLD {
        zstd::bulk::compress(&payload, 1)
            .ok()
            .and_then(|compressed| {
                (compressed.len() + 4 < payload.len() * 9 / 10).then_some(4 + compressed.len())
            })
    } else if payload.len() >= FRAME_COMPRESSED_LZ4_THRESHOLD {
        let compressed = lz4_flex::block::compress_prepend_size(&payload);
        (compressed.len() < payload.len() * 9 / 10).then_some(compressed.len())
    } else {
        None
    };
    4 + compressed_len.unwrap_or(payload.len())
}

#[derive(Serialize)]
struct NaiveTurnQueueEntry {
    id: TurnQueueId,
    kind: TurnQueueKind,
    text: String,
    attachments: Vec<Attachment>,
}

fn entries(count: usize, attachment_bytes: usize) -> Vec<TurnQueueEntry> {
    (0..count)
        .map(|index| TurnQueueEntry {
            id: TurnQueueId::from_u128(index as u128 + 1),
            kind: TurnQueueKind::Prompt,
            text: format!("follow-up {index}: inspect the distributed queue behavior").into(),
            attachment_count: usize::from(attachment_bytes > 0),
            attachment_revision: 0,
        })
        .collect()
}

#[allow(dead_code)]
#[derive(Clone)]
struct OwnedTurnQueueEntry {
    id: TurnQueueId,
    kind: TurnQueueKind,
    text: String,
    attachment_count: usize,
    attachment_revision: u32,
}

fn owned_entries(count: usize) -> Vec<OwnedTurnQueueEntry> {
    (0..count)
        .map(|index| OwnedTurnQueueEntry {
            id: TurnQueueId::from_u128(index as u128 + 1),
            kind: TurnQueueKind::Prompt,
            text: format!("follow-up {index}: inspect the distributed queue behavior"),
            attachment_count: 0,
            attachment_revision: 0,
        })
        .collect()
}

fn naive_entries(count: usize, attachment_bytes: usize) -> Vec<NaiveTurnQueueEntry> {
    (0..count)
        .map(|index| NaiveTurnQueueEntry {
            id: TurnQueueId::from_u128(index as u128 + 1),
            kind: TurnQueueKind::Prompt,
            text: format!("follow-up {index}: inspect the distributed queue behavior"),
            attachments: if attachment_bytes == 0 {
                Vec::new()
            } else {
                vec![Attachment::Image {
                    mime: "image/png".into(),
                    data: vec![7; attachment_bytes].into(),
                }]
            },
        })
        .collect()
}

fn live_bytes(stats: Stats) -> isize {
    stats.bytes_allocated as isize - stats.bytes_deallocated as isize + stats.bytes_reallocated
}

fn measure_live<T>(build: impl FnOnce() -> T) -> isize {
    let before = live_bytes(GLOBAL.stats());
    let value = build();
    let after = live_bytes(GLOBAL.stats());
    black_box(&value);
    after - before
}

fn edit_uplink() {
    let image = |bytes| Attachment::Image {
        mime: "image/png".into(),
        data: vec![7; bytes].into(),
    };
    let edit_command = |attachments: Option<Vec<Attachment>>| EngineCommand::EditQueuedPrompt {
        session: SessionId::from_u128(1),
        id: TurnQueueId::from_u128(1),
        text: "edited follow-up: inspect the distributed queue behavior".into(),
        attachments,
    };
    for attachment_bytes in [1_024, 65_536] {
        let text_only = bincode::serialize(&edit_command(None)).unwrap().len();
        let replacement = bincode::serialize(&edit_command(Some(vec![image(attachment_bytes)])))
            .unwrap()
            .len();
        println!(
            "edit_uplink attachment_bytes={attachment_bytes} text_only_command_bytes={text_only} replacement_command_bytes={replacement} retransmission_reduction={:.1}x",
            replacement as f64 / text_only as f64,
        );
    }
    for (existing_bytes, added_bytes) in [(1_024, 1_024), (65_536, 1_024), (65_536, 65_536)] {
        let existing = image(existing_bytes);
        let added = image(added_bytes);
        let replacement =
            bincode::serialize(&edit_command(Some(vec![existing.clone(), added.clone()])))
                .unwrap()
                .len();
        let splice_total = bincode::serialize(&EngineCommand::SpliceQueuedPromptAttachments {
            session: SessionId::from_u128(1),
            id: TurnQueueId::from_u128(1),
            text: Some("edited follow-up: inspect the distributed queue behavior".into()),
            start: 1,
            remove: 0,
            insert: vec![added],
        })
        .unwrap()
        .len();
        println!(
            "splice_append_uplink existing_attachment_bytes={existing_bytes} added_attachment_bytes={added_bytes} replacement_command_bytes={replacement} splice_command_bytes={splice_total} retransmission_reduction={:.1}x",
            replacement as f64 / splice_total as f64,
        );
    }
    for (kept_bytes, removed_bytes) in [(1_024, 65_536), (65_536, 1_024)] {
        let replacement = bincode::serialize(&edit_command(Some(vec![image(kept_bytes)])))
            .unwrap()
            .len();
        let splice = bincode::serialize(&EngineCommand::SpliceQueuedPromptAttachments {
            session: SessionId::from_u128(1),
            id: TurnQueueId::from_u128(1),
            text: Some("edited follow-up: inspect the distributed queue behavior".into()),
            start: 1,
            remove: 1,
            insert: Vec::new(),
        })
        .unwrap()
        .len();
        println!(
            "splice_remove_uplink kept_attachment_bytes={kept_bytes} removed_attachment_bytes={removed_bytes} replacement_command_bytes={replacement} splice_command_bytes={splice} retransmission_reduction={:.1}x",
            replacement as f64 / splice as f64,
        );
    }
}

fn payload_memory() {
    for (count, attachment_bytes) in [(1, 0), (1, 65_536), (32, 0), (32, 1_024), (256, 1_024)] {
        let compact = bincode::serialize(&entries(count, attachment_bytes))
            .unwrap()
            .len();
        let naive = bincode::serialize(&naive_entries(count, attachment_bytes))
            .unwrap()
            .len();
        let compact_live = measure_live(|| entries(count, attachment_bytes));
        let naive_live = measure_live(|| naive_entries(count, attachment_bytes));
        println!(
            "payload entries={count} attachment_bytes={attachment_bytes} compact_bytes={compact} naive_full_prompt_bytes={naive} serialized_reduction={:.1}x compact_live_bytes={compact_live} naive_live_bytes={naive_live} live_memory_reduction={:.1}x",
            naive as f64 / compact as f64,
            naive_live as f64 / compact_live.max(1) as f64,
        );
    }
}

fn clone_memory() {
    for count in [32, 256] {
        const COPIES: usize = 8;
        let shared_live = measure_live(|| {
            let base = entries(count, 0);
            (0..COPIES).map(|_| base.clone()).collect::<Vec<_>>()
        });
        let owned_live = measure_live(|| {
            let base = owned_entries(count);
            (0..COPIES).map(|_| base.clone()).collect::<Vec<_>>()
        });
        println!(
            "clone_memory entries={count} copies={COPIES} shared_text_live_bytes={shared_live} owned_text_live_bytes={owned_live} clone_memory_reduction={:.1}x",
            owned_live as f64 / shared_live.max(1) as f64,
        );
    }
}

fn tcp_target(endpoint: &str) -> &str {
    endpoint.strip_prefix("tcp://").unwrap_or(endpoint)
}

async fn spawn_counting_proxy(target: &str) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
    let bytes = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&bytes);
    let target = target.to_owned();
    tokio::spawn(async move {
        loop {
            let Ok((client, _)) = listener.accept().await else {
                continue;
            };
            let counted = Arc::clone(&counted);
            let target = target.clone();
            tokio::spawn(async move {
                let Ok(server) = TcpStream::connect(tcp_target(&target)).await else {
                    return;
                };
                let (mut client_read, mut client_write) = client.into_split();
                let (mut server_read, mut server_write) = server.into_split();
                let upstream = tokio::spawn(async move {
                    let _ = tokio::io::copy(&mut client_read, &mut server_write).await;
                });
                let downstream = tokio::spawn(async move {
                    let mut buffer = vec![0_u8; 64 * 1024];
                    while let Ok(read) = server_read.read(&mut buffer).await {
                        if read == 0 {
                            break;
                        }
                        counted.fetch_add(read, Ordering::Relaxed);
                        if client_write.write_all(&buffer[..read]).await.is_err() {
                            break;
                        }
                    }
                });
                let _ = upstream.await;
                downstream.abort();
            });
        }
    });
    (endpoint, bytes)
}

async fn wait_wire_idle(bytes: &AtomicUsize) {
    let mut last = bytes.load(Ordering::Relaxed);
    loop {
        tokio::time::sleep(Duration::from_millis(10)).await;
        let current = bytes.load(Ordering::Relaxed);
        if current == last {
            return;
        }
        last = current;
    }
}

#[derive(Clone, Copy)]
enum MutationWorkload {
    Reorder,
    Churn,
    Edit,
}

impl MutationWorkload {
    fn label(self) -> &'static str {
        match self {
            Self::Reorder => "reorder",
            Self::Churn => "churn",
            Self::Edit => "edit",
        }
    }
}

async fn collect_round(
    events: &mut mpsc::UnboundedReceiver<EngineEvent>,
    session: SessionId,
    final_marker: &str,
) -> (usize, usize, usize) {
    let mut count = 0;
    let mut bytes = 0;
    let mut wire_bytes = 0;
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(event) = events.recv().await {
            bytes += bincode::serialized_size(&event).unwrap() as usize;
            wire_bytes += encoded_event_frame_len(&event);
            match event {
                EngineEvent::TurnQueue {
                    session: queued_session,
                    entries,
                } => {
                    if queued_session != session {
                        continue;
                    }
                    count += 1;
                    if entries.iter().any(|entry| &*entry.text == final_marker) {
                        return (count, bytes, wire_bytes);
                    }
                }
                EngineEvent::TurnQueueChanges {
                    session: queued_session,
                    changes,
                } => {
                    if queued_session != session {
                        continue;
                    }
                    count += 1;
                    if changes.iter().any(|change| {
                        matches!(
                            change,
                            TurnQueueChange::Enqueued { entry }
                                if &*entry.text == final_marker
                        )
                    }) {
                        return (count, bytes, wire_bytes);
                    }
                }
                _ => {}
            }
        }
        panic!("remote engine event stream closed");
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {final_marker}"))
}

async fn remote_propagation(
    clients: usize,
    queue_len: usize,
    mutations: usize,
    rounds: usize,
    paced: bool,
    workload: MutationWorkload,
) {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
    let (server_commands, _server_inbox) = mpsc::unbounded_channel();
    let (engine_outbox, engine_events) = mpsc::unbounded_channel();
    let server = tokio::spawn(serve_remote_engine(
        listener,
        "bench-token".into(),
        hl_core::NodeId::from_u128(91),
        "queue-bench".into(),
        EngineHandle {
            commands: server_commands,
            events: engine_events,
        },
    ));
    engine_outbox
        .send(EngineEvent::Snapshot(Snapshot::default()))
        .unwrap();
    let (client_endpoint, server_wire_bytes) = spawn_counting_proxy(&endpoint).await;

    let client_count = clients;
    let mut clients: Vec<_> = (0..client_count)
        .map(|index| {
            connect_remote(RemoteClientOptions {
                endpoint: client_endpoint.clone(),
                token: "bench-token".into(),
                client: format!("bench-client-{index}"),
            })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(50)).await;
    wait_wire_idle(&server_wire_bytes).await;

    let session = SessionId::from_u128(92);
    let mut queue_state = entries(queue_len, 0);
    let initial_full = EngineEvent::TurnQueue {
        session,
        entries: queue_state.clone(),
    };
    let setup_bytes = bincode::serialize(&initial_full).unwrap().len();
    let setup_wire_bytes = encoded_event_frame_len(&initial_full);
    engine_outbox.send(initial_full).unwrap();
    let mut next_entry = queue_len as u128 + 1;
    let mut latencies = Vec::new();
    let mut live_counts = Vec::new();
    let mut live_byte_ratios = Vec::new();
    let mut live_bytes = Vec::new();
    let mut live_wire_bytes = Vec::new();
    let mut live_wire_ratios = Vec::new();
    let mut naive_replay_bytes = setup_bytes;
    let mut naive_replay_wire_bytes = setup_wire_bytes;
    let mut naive_replay_events = 1usize;
    for round in 0..rounds {
        let final_marker = format!("round-{round}-mutation-{mutations}");
        let round_wire_start = server_wire_bytes.load(Ordering::Relaxed);
        let mut final_sent = None;
        let mut naive_round_bytes = 0;
        let mut naive_round_wire_bytes = 0;
        for mutation in 0..mutations {
            let final_mutation = mutation + 1 == mutations;
            let editing = matches!(workload, MutationWorkload::Edit);
            let id = if editing {
                queue_state[mutation % queue_state.len()].id
            } else {
                TurnQueueId::from_u128(next_entry)
            };
            let entry = TurnQueueEntry {
                id,
                kind: TurnQueueKind::Prompt,
                text: if final_mutation {
                    final_marker.clone().into()
                } else {
                    format!("round-{round}-mutation-{mutation}").into()
                },
                attachment_count: 0,
                attachment_revision: 0,
            };
            if !editing {
                next_entry += 1;
            }
            let enqueue = final_mutation
                || match workload {
                    MutationWorkload::Reorder => mutation % 8 == 0,
                    MutationWorkload::Churn | MutationWorkload::Edit => true,
                };
            let mut changes = Vec::new();
            if enqueue {
                changes.push(TurnQueueChange::Enqueued { entry });
                apply_turn_queue_changes(&mut queue_state, &changes);
            }
            let trim_at = match workload {
                MutationWorkload::Reorder => queue_len + 8,
                MutationWorkload::Churn | MutationWorkload::Edit => queue_len,
            };
            if queue_state.len() > trim_at {
                let id = queue_state[0].id;
                let removal = TurnQueueChange::Removed { id };
                apply_turn_queue_changes(&mut queue_state, std::slice::from_ref(&removal));
                changes.push(removal);
            }
            let move_every = match workload {
                MutationWorkload::Reorder => 2,
                MutationWorkload::Churn | MutationWorkload::Edit => 4,
            };
            if !editing && mutation % move_every == 1 && queue_state.len() > 1 {
                let id = queue_state[0].id;
                let movement = TurnQueueChange::Moved {
                    id,
                    position: queue_state.len() - 1,
                };
                apply_turn_queue_changes(&mut queue_state, std::slice::from_ref(&movement));
                changes.push(movement);
            }
            if changes.is_empty() {
                let id = queue_state[0].id;
                let movement = TurnQueueChange::Moved {
                    id,
                    position: queue_state.len() - 1,
                };
                apply_turn_queue_changes(&mut queue_state, std::slice::from_ref(&movement));
                changes.push(movement);
            }

            let naive_full = EngineEvent::TurnQueue {
                session,
                entries: queue_state.clone(),
            };
            let naive_len = bincode::serialize(&naive_full).unwrap().len();
            naive_round_bytes += naive_len;
            naive_round_wire_bytes += encoded_event_frame_len(&naive_full);
            naive_replay_bytes += naive_len;
            naive_replay_wire_bytes += encoded_event_frame_len(&naive_full);
            naive_replay_events += 1;

            if final_mutation {
                final_sent = Some(Instant::now());
            }
            engine_outbox
                .send(EngineEvent::TurnQueueChanges { session, changes })
                .unwrap();
            if paced {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
        let start = final_sent.expect("every round sends a final mutation");
        let mut counts = Vec::new();
        let mut bytes_seen = Vec::new();
        for client in &mut clients {
            let (count, bytes, _) = collect_round(&mut client.events, session, &final_marker).await;
            let (count, bytes) = if round == 0 {
                (count.saturating_sub(1), bytes.saturating_sub(setup_bytes))
            } else {
                (count, bytes)
            };
            counts.push(count);
            bytes_seen.push(bytes);
        }
        latencies.push(start.elapsed().as_secs_f64() * 1000.0);
        live_counts.push(counts.iter().sum::<usize>() as f64 / counts.len() as f64);
        let median_round_bytes = bytes_seen.iter().sum::<usize>() as f64 / bytes_seen.len() as f64;
        live_bytes.push(median_round_bytes);
        live_byte_ratios.push(naive_round_bytes as f64 / median_round_bytes.max(1.0));
        let measured_wire = server_wire_bytes
            .load(Ordering::Relaxed)
            .saturating_sub(round_wire_start) as f64
            / client_count as f64;
        live_wire_bytes.push(measured_wire);
        live_wire_ratios.push(naive_round_wire_bytes as f64 / measured_wire.max(1.0));
    }
    latencies.sort_by(f64::total_cmp);
    live_counts.sort_by(f64::total_cmp);
    live_byte_ratios.sort_by(f64::total_cmp);
    live_bytes.sort_by(f64::total_cmp);
    live_wire_bytes.sort_by(f64::total_cmp);
    live_wire_ratios.sort_by(f64::total_cmp);
    let median_latency = latencies[latencies.len() / 2];
    let median_live = live_counts[live_counts.len() / 2];
    let median_live_bytes = live_bytes[live_bytes.len() / 2];
    let median_byte_reduction = live_byte_ratios[live_byte_ratios.len() / 2];
    let median_live_wire_bytes = live_wire_bytes[live_wire_bytes.len() / 2];
    let median_wire_reduction = live_wire_ratios[live_wire_ratios.len() / 2];

    let replay_wire_start = server_wire_bytes.load(Ordering::Relaxed);
    let mut late = connect_remote(RemoteClientOptions {
        endpoint: client_endpoint,
        token: "bench-token".into(),
        client: "late-client".into(),
    });
    let (late_events, late_bytes, _) = collect_round(
        &mut late.events,
        session,
        &format!("round-{}-mutation-{mutations}", rounds - 1),
    )
    .await;
    let late_wire_bytes = server_wire_bytes
        .load(Ordering::Relaxed)
        .saturating_sub(replay_wire_start);
    let naive_live_events = mutations;
    println!(
        "remote workload={} clients={client_count} queue_entries={queue_len} mutations_per_round={mutations} median_final_propagation_ms={median_latency:.3} median_live_events_per_client={median_live:.1} median_live_event_bytes_per_round={median_live_bytes:.0} median_live_wire_bytes_per_round={median_live_wire_bytes:.0} naive_live_events={naive_live_events} live_event_reduction={:.1}x event_byte_reduction={median_byte_reduction:.1}x wire_byte_reduction={median_wire_reduction:.1}x late_replay_queue_events={late_events} late_replay_bytes={late_bytes} late_replay_wire_bytes={late_wire_bytes} naive_replay_events={naive_replay_events} naive_replay_bytes={naive_replay_bytes} naive_replay_wire_bytes={naive_replay_wire_bytes} replay_event_reduction={:.1}x replay_byte_reduction={:.1}x replay_wire_reduction={:.1}x",
        format_args!(
            "{}-{}",
            if paced { "paced" } else { "burst" },
            workload.label()
        ),
        naive_live_events as f64 / median_live,
        naive_replay_events as f64 / late_events as f64,
        naive_replay_bytes as f64 / late_bytes.max(1) as f64,
        naive_replay_wire_bytes as f64 / late_wire_bytes.max(1) as f64,
    );
    server.abort();
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    edit_uplink();
    payload_memory();
    clone_memory();
    let clients = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(4);
    let queue_len = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(32);
    let mutations = std::env::args()
        .nth(3)
        .and_then(|value| value.parse().ok())
        .unwrap_or(128);
    let rounds = std::env::args()
        .nth(4)
        .and_then(|value| value.parse().ok())
        .unwrap_or(5);
    for workload in [
        MutationWorkload::Reorder,
        MutationWorkload::Churn,
        MutationWorkload::Edit,
    ] {
        remote_propagation(clients, queue_len, mutations, rounds, false, workload).await;
        remote_propagation(clients, queue_len, mutations, rounds, true, workload).await;
    }
}

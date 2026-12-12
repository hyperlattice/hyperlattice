use hl_core::{
    Attachment, EngineEvent, SessionId, Snapshot, TurnQueueEntry, TurnQueueId, TurnQueueKind,
};
use hl_engine::EngineHandle;
use hl_engine::remote::{RemoteClientOptions, connect_remote, serve_remote_engine};
use serde::Serialize;
use stats_alloc::{INSTRUMENTED_SYSTEM, Stats};
use std::hint::black_box;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

#[global_allocator]
static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> = &INSTRUMENTED_SYSTEM;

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
            text: format!("follow-up {index}: inspect the distributed queue behavior"),
            attachment_count: usize::from(attachment_bytes > 0),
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
                    data: vec![7; attachment_bytes],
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

async fn collect_round(
    events: &mut mpsc::UnboundedReceiver<EngineEvent>,
    session: SessionId,
    final_marker: &str,
) -> usize {
    let mut count = 0;
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(event) = events.recv().await {
            let EngineEvent::TurnQueue {
                session: queued_session,
                entries,
            } = event
            else {
                continue;
            };
            if queued_session != session {
                continue;
            }
            count += 1;
            if entries
                .first()
                .is_some_and(|entry| entry.text == final_marker)
            {
                return count;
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

    let client_count = clients;
    let mut clients: Vec<_> = (0..client_count)
        .map(|index| {
            connect_remote(RemoteClientOptions {
                endpoint: endpoint.clone(),
                token: "bench-token".into(),
                client: format!("bench-client-{index}"),
            })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(50)).await;

    let session = SessionId::from_u128(92);
    let mut latencies = Vec::new();
    let mut live_counts = Vec::new();
    for round in 0..rounds {
        let final_marker = format!("round-{round}-mutation-{mutations}");
        for mutation in 0..mutations {
            let mut round_entries = entries(queue_len, 0);
            round_entries[0].text = if mutation + 1 == mutations {
                final_marker.clone()
            } else {
                format!("round-{round}-mutation-{mutation}")
            };
            engine_outbox
                .send(EngineEvent::TurnQueue {
                    session,
                    entries: round_entries,
                })
                .unwrap();
            if paced {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
        let start = Instant::now();
        let mut counts = Vec::new();
        for client in &mut clients {
            counts.push(collect_round(&mut client.events, session, &final_marker).await);
        }
        latencies.push(start.elapsed().as_secs_f64() * 1000.0);
        live_counts.push(counts.iter().sum::<usize>() as f64 / counts.len() as f64);
    }
    latencies.sort_by(f64::total_cmp);
    live_counts.sort_by(f64::total_cmp);
    let median_latency = latencies[latencies.len() / 2];
    let median_live = live_counts[live_counts.len() / 2];

    let mut late = connect_remote(RemoteClientOptions {
        endpoint,
        token: "bench-token".into(),
        client: "late-client".into(),
    });
    let late_events = collect_round(
        &mut late.events,
        session,
        &format!("round-{}-mutation-{mutations}", rounds - 1),
    )
    .await;
    println!(
        "remote workload={} clients={client_count} queue_entries={queue_len} mutations_per_round={mutations} median_final_propagation_ms={median_latency:.3} median_live_events_per_client={median_live:.1} naive_live_events={mutations} live_event_reduction={:.1}x late_replay_queue_events={late_events} naive_replay_events={} replay_reduction={:.1}x",
        if paced { "paced" } else { "burst" },
        mutations as f64 / median_live,
        mutations * rounds,
        (mutations * rounds) as f64 / late_events as f64,
    );
    server.abort();
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    payload_memory();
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
    remote_propagation(clients, queue_len, mutations, rounds, false).await;
    remote_propagation(clients, queue_len, mutations, rounds, true).await;
}

use std::collections::HashMap;
use std::hint::black_box;
use std::time::{Duration, Instant};

use hl_mux::model::{Event, PaneId};
use tokio::sync::{broadcast, oneshot};

fn event_memory(event: &Event) -> usize {
    std::mem::size_of::<Event>() + serde_json::to_vec(event).map_or(0, |bytes| bytes.len())
}

#[tokio::main]
async fn main() {
    let jobs = 128usize;
    let rounds = 30usize;
    let mut event = Event::new("pane_exited");
    let target = PaneId::new();
    event.pane = Some(target.clone());
    event.data = serde_json::json!({
        "exit_status": 23,
        "output": "x".repeat(16 * 1024),
    });
    let serialized_event_memory = event_memory(&event);

    let mut broadcast_time = Duration::MAX;
    let mut broadcast_checksum = 0usize;
    for _ in 0..rounds {
        let (sender, _) = broadcast::channel(jobs + 1);
        let mut receivers = (0..jobs).map(|_| sender.subscribe()).collect::<Vec<_>>();
        let begin = Instant::now();
        let _ = sender.send(event.clone());
        for receiver in &mut receivers {
            let received = receiver.recv().await.unwrap();
            broadcast_checksum += received.kind.len()
                + received
                    .data
                    .get("exit_status")
                    .and_then(serde_json::Value::as_i64)
                    .unwrap_or_default() as usize;
        }
        broadcast_time = broadcast_time.min(begin.elapsed());
    }
    black_box(broadcast_checksum);
    let broadcast_memory = jobs * serialized_event_memory;

    let mut routed_time = Duration::MAX;
    let mut routed_checksum = 0usize;
    for _ in 0..rounds {
        let mut waiters: HashMap<String, Vec<oneshot::Sender<Option<i32>>>> = HashMap::new();
        let (sender, receiver) = oneshot::channel();
        waiters.insert(target.as_str().to_owned(), vec![sender]);
        for index in 1..jobs {
            let (noise_sender, _) = oneshot::channel();
            waiters.insert(format!("pane:noise-{index}"), vec![noise_sender]);
        }
        let begin = Instant::now();
        let entries = waiters.remove(target.as_str()).unwrap_or_default();
        for sender in entries {
            let _ = sender.send(
                event
                    .data
                    .get("exit_status")
                    .and_then(serde_json::Value::as_i64)
                    .map(|code| code as i32),
            );
        }
        routed_checksum += receiver.await.unwrap().unwrap_or_default() as usize;
        routed_time = routed_time.min(begin.elapsed());
    }
    black_box(routed_checksum);
    let routed_memory = std::mem::size_of::<Option<i32>>();

    println!(
        "waiters={jobs} rounds={rounds}\ncompletion-fanout broadcast={broadcast_time:?} routed={routed_time:?} speedup={:.1}x\ncompletion-memory broadcast={broadcast_memory}B routed={routed_memory}B reduction={:.1}x",
        broadcast_time.as_secs_f64() / routed_time.as_secs_f64(),
        broadcast_memory as f64 / routed_memory.max(1) as f64,
    );
}

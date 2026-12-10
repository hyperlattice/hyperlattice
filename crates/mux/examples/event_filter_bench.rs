use hl_mux::client::MuxClient;
use hl_mux::server::run_server;
use hl_mux::wire::{Request, Response, SpawnRequest};
use std::time::{Duration, Instant};

fn spawn() -> SpawnRequest {
    SpawnRequest {
        argv: vec!["/bin/bash".into()],
        cwd: None,
        keep_open: false,
        shell: None,
        shell_none: true,
        interactive: false,
        env: vec![],
        label: None,
        scrollback: Some(128),
    }
}
async fn subscribe(client: &MuxClient, session: &str, pane: Option<String>) {
    client
        .request(Request::SubscribeEvents {
            session: Some(session.into()),
            pane,
            window: None,
            all: false,
            kinds: vec!["pane_output".into()],
        })
        .await
        .unwrap();
}
async fn measure(
    events: &mut tokio::sync::broadcast::Receiver<hl_mux::model::Event>,
) -> (Duration, usize, usize) {
    let start = Instant::now();
    let mut bytes = 0;
    let mut count = 0;
    while let Ok(event) = events.try_recv() {
        count += 1;
        bytes += serde_json::to_vec(&event).unwrap().len();
    }
    (start.elapsed(), bytes, count)
}
#[tokio::main]
async fn main() {
    let panes = std::env::args()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(128);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    tokio::spawn(run_server(root.clone(), 128));
    let client = loop {
        if let Ok(c) = MuxClient::connect_root(&root, false).await {
            break c;
        };
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: None,
            window_label: None,
            spawn: spawn(),
        })
        .await
        .unwrap()
    else {
        panic!()
    };
    let session = created.session_id.to_string();
    let mut ids = created.pane_ids.clone();
    for _ in 1..panes {
        let Response::CreatedPane(p) = client
            .request(Request::CreatePane {
                session: Some(session.clone()),
                window: None,
                anchor: None,
                direction: Some(hl_mux::model::SplitDirection::Right),
                ratio: 50,
                new_window: false,
                focus: false,
                spawn: spawn(),
            })
            .await
            .unwrap()
        else {
            panic!()
        };
        ids.push(p.pane_ids[0].clone());
    }
    let watched = ids[0].to_string();
    let mut all_events = client.events();
    subscribe(&client, &session, None).await;
    let filtered_client = MuxClient::connect_root(&root, false).await.unwrap();
    let mut filtered_events = filtered_client.events();
    subscribe(&filtered_client, &session, Some(watched.clone())).await;
    for pane in &ids {
        client.input(pane, b"printf x\n").await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (all_time, all_bytes, all_count) = measure(&mut all_events).await;
    let (filtered_time, filtered_bytes, filtered_count) = measure(&mut filtered_events).await;
    println!("panes={panes}");
    println!(
        "targeted-watch unfiltered={all_time:?} server-filtered={filtered_time:?} speedup={:.1}x",
        all_time.as_secs_f64() / filtered_time.as_secs_f64()
    );
    println!(
        "targeted-watch event-memory unfiltered={all_bytes}B server-filtered={filtered_bytes}B reduction={:.1}x",
        all_bytes as f64 / filtered_bytes.max(1) as f64
    );
    println!("events unfiltered={all_count} server-filtered={filtered_count}");
}

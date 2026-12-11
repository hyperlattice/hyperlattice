use hl_mux::client::MuxClient;
use hl_mux::server::run_server;
use hl_mux::wire::{Request, Response, SpawnRequest};
use std::time::{Duration, Instant};

fn shell_spawn() -> SpawnRequest {
    SpawnRequest {
        argv: vec!["/bin/bash".into()],
        cwd: None,
        keep_open: false,
        shell: None,
        shell_none: true,
        interactive: false,
        env: vec![],
        label: None,
        scrollback: Some(32),
        resume: false,
        rows: None,
        cols: None,
        stream_output: false,
        client_terminal: false,
    }
}

#[tokio::main]
async fn main() {
    let panes = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(128);
    let rounds = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(200);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    tokio::spawn(run_server(root.clone(), 32));
    let client = loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            break client;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("activity-events-bench".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let mut pane_ids = created.pane_ids.clone();
    for _ in 1..panes {
        let Response::CreatedPane(created_pane) = client
            .request(Request::CreatePane {
                session: Some(session.clone()),
                window: None,
                anchor: None,
                direction: Some(hl_mux::model::SplitDirection::Right),
                ratio: 50,
                new_window: false,
                focus: false,
                spawn: shell_spawn(),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        pane_ids.push(created_pane.pane_ids[0].clone());
    }

    let mut events = client.events();
    client
        .request(Request::SubscribeEvents {
            pane: None,
            window: None,
            session: Some(session.clone()),
            all: false,
            kinds: vec!["pane_activity_changed".into()],
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    while events.try_recv().is_ok() {}
    for pane in &pane_ids {
        client
            .input(
                pane,
                b"printf '\\033]7501;state=working:app=cargo\\033\\\\'\n",
            )
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(400)).await;

    let poll_started = Instant::now();
    let mut poll_bytes = 0usize;
    let mut poll_activities = 0usize;
    for _ in 0..rounds {
        let Response::PaneActivities(activities) = client
            .request(Request::ListPaneActivities {
                session: Some(session.clone()),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        poll_bytes += serde_json::to_vec(&activities).unwrap().len();
        poll_activities += activities.len();
    }
    let poll_elapsed = poll_started.elapsed();

    tokio::time::sleep(Duration::from_millis(250)).await;
    let event_started = Instant::now();
    let mut event_bytes = 0usize;
    let mut event_count = 0usize;
    while let Ok(event) = events.try_recv() {
        event_bytes += serde_json::to_vec(&event).unwrap().len();
        event_count += 1;
    }
    let event_elapsed = event_started.elapsed().max(Duration::from_nanos(1));

    println!("panes={panes} rounds={rounds}");
    println!(
        "transition-watch status-poll={:?} activity-events={:?} speedup={:.1}x",
        poll_elapsed,
        event_elapsed,
        poll_elapsed.as_secs_f64() / event_elapsed.as_secs_f64()
    );
    println!(
        "transition-watch status-memory status-poll={}B activity-events={}B reduction={:.1}x",
        poll_bytes,
        event_bytes,
        poll_bytes as f64 / event_bytes.max(1) as f64
    );
    println!("activities={poll_activities} events={event_count}");
}

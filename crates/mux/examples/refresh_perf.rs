use base64::Engine as _;
use hl_mux::client::MuxClient;
use hl_mux::server::run_server;
use hl_mux::wire::{Request, Response, SpawnRequest};
use std::time::Instant;

fn spawn(label: String) -> SpawnRequest {
    SpawnRequest {
        argv: vec!["/bin/sh".into()],
        cwd: None,
        keep_open: false,
        shell: None,
        shell_none: true,
        interactive: false,
        env: Vec::new(),
        label: Some(label),
        scrollback: Some(2_000),
    }
}

fn rss_mib() -> Option<f64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let kb = status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))?
        .split_whitespace()
        .next()?
        .parse::<f64>()
        .ok()?;
    Some(kb / 1024.0)
}

#[tokio::main]
async fn main() -> eyre::Result<()> {
    let panes = std::env::args()
        .nth(1)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(100);
    let temporary = tempfile::tempdir()?;
    let root = temporary.path().join("mux");
    let server_root = root.clone();
    let server = tokio::spawn(async move { run_server(server_root, 2_000).await });
    let client = loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            break client;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("perf".into()),
            window_label: None,
            spawn: spawn("pane-0".into()),
        })
        .await?
    else {
        eyre::bail!("unexpected new-session response");
    };
    let session = created.session_id.to_string();
    let mut ids = created.pane_ids;
    for index in 1..panes {
        let Response::CreatedPane(pane) = client
            .request(Request::CreatePane {
                session: Some(session.clone()),
                window: None,
                anchor: None,
                direction: None,
                ratio: 50,
                new_window: false,
                focus: false,
                spawn: spawn(format!("pane-{index}")),
            })
            .await?
        else {
            eyre::bail!("unexpected create-pane response");
        };
        ids.extend(pane.pane_ids);
    }

    let per_worker_start = Instant::now();
    for id in &ids {
        let client = MuxClient::connect_root(&root, false).await?;
        let Response::Pane(_) = client
            .request(Request::InspectPane {
                target: id.to_string(),
                session: Some(session.clone()),
            })
            .await?
        else {
            eyre::bail!("unexpected inspect response");
        };
    }
    let per_worker = per_worker_start.elapsed();
    let per_worker_rss = rss_mib();

    let batch_start = Instant::now();
    let shared = MuxClient::connect_root(&root, false).await?;
    let Response::Panes(listed) = shared
        .request(Request::ListPanes {
            session: Some(session.clone()),
        })
        .await?
    else {
        eyre::bail!("unexpected list response");
    };
    assert_eq!(listed.len(), panes);
    let batch = batch_start.elapsed();
    let batch_rss = rss_mib();

    let Response::CreatedSession(capture_session) = shared
        .request(Request::NewSession {
            label: Some("capture-perf".into()),
            window_label: None,
            spawn: spawn("capture".into()),
        })
        .await?
    else {
        eyre::bail!("unexpected capture-session response");
    };
    let session = capture_session.session_id.to_string();
    let first = capture_session.pane_ids[0].to_string();
    let done = temporary.path().join("capture-done");
    let command = format!(
        "i=0; while [ $i -lt 2000 ]; do echo row-$i-xxxxxxxxxxxxxxxxxxxx; i=$((i+1)); done; echo done > {};\n",
        done.display()
    );
    shared
        .request(Request::Input {
            pane: first.clone(),
            session: Some(session.clone()),
            data_base64: base64::engine::general_purpose::STANDARD.encode(command),
        })
        .await?;
    let deadline = Instant::now() + std::time::Duration::from_secs(10);
    while !done.exists() && Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(done.exists(), "capture benchmark output timed out");
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    async fn capture_len(
        client: &MuxClient,
        pane: &str,
        session: &str,
        tail_lines: Option<usize>,
    ) -> eyre::Result<(usize, std::time::Duration)> {
        let started = Instant::now();
        let Response::Capture(capture) = client
            .request(Request::Capture {
                pane: Some(pane.into()),
                session: Some(session.into()),
                window: None,
                format: hl_mux::model::CaptureFormat::Text,
                trim: false,
                unwrap: false,
                tail_lines,
            })
            .await?
        else {
            eyre::bail!("unexpected capture response");
        };
        Ok((capture.bytes_base64.len(), started.elapsed()))
    }
    let (full_len, full_capture) = capture_len(&shared, &first, &session, None).await?;
    let (tail_len, tail_capture) = capture_len(&shared, &first, &session, Some(20)).await?;
    println!(
        "capture_full              {:?}  encoded_bytes={}",
        full_capture, full_len
    );
    println!(
        "capture_tail_20           {:?}  encoded_bytes={}",
        tail_capture, tail_len
    );
    println!(
        "capture_payload_reduction {:.1}x",
        full_len as f64 / tail_len.max(1) as f64
    );
    println!(
        "capture_speedup           {:.1}x",
        full_capture.as_secs_f64() / tail_capture.as_secs_f64().max(0.000001)
    );

    let _ = shared.request(Request::ServerStop).await;
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), server).await;
    println!(
        "per_worker_connect_inspect  {:?}  panes={}  peak_rss_mib={:.2}",
        per_worker,
        panes,
        per_worker_rss.unwrap_or(0.0)
    );
    println!(
        "shared_connect_list_panes   {:?}  panes={}  peak_rss_mib={:.2}",
        batch,
        panes,
        batch_rss.unwrap_or(0.0)
    );
    println!(
        "speedup                     {:.1}x",
        per_worker.as_secs_f64() / batch.as_secs_f64().max(0.000001)
    );
    println!("connection_count            {} -> 1", panes + 1);
    println!("request_count               {} -> 1", panes);
    Ok(())
}

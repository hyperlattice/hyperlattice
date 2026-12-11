// quick throughput probe: stream shell output through mux vs direct pty
use hl_mux::client::MuxClient;
use hl_mux::wire::{Request, Response, SpawnRequest};
use std::time::Instant;

#[tokio::main]
async fn main() {
    let bytes_wanted: usize = std::env::args()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(8 * 1024 * 1024);
    let data = std::env::temp_dir().join(format!("hl-tput-{}", uuid::Uuid::new_v4()));
    let root = data.join("mux");
    std::fs::create_dir_all(&root).unwrap();
    // start daemon with the real hyperlattice binary (examples cannot self-host)
    let hl = std::env::var("HL_BIN").unwrap_or_else(|_| "target/debug/hyperlattice".into());
    assert!(
        std::process::Command::new(&hl)
            .arg("--data-dir")
            .arg(&data)
            .args(["mux", "server", "start"])
            .status()
            .unwrap()
            .success()
    );
    let client = {
        let mut c = None;
        for _ in 0..50 {
            match MuxClient::connect_root(&root, false).await {
                Ok(x) => {
                    c = Some(x);
                    break;
                }
                Err(_) => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
            }
        }
        c.expect("server starts")
    };
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("tput".into()),
            window_label: None,
            spawn: SpawnRequest {
                argv: vec!["/bin/bash".into()],
                cwd: None,
                keep_open: false,
                shell: None,
                shell_none: true,
                interactive: false,
                env: vec![],
                label: None,
                scrollback: Some(0),
                rows: Some(24),
                cols: Some(80),
                stream_output: true,
                resume: false,
            },
        })
        .await
        .unwrap()
    else {
        panic!("no session")
    };
    let pane = created.pane_ids[0].clone();
    let mut outputs = client.outputs();
    let id = pane.to_string();
    client
        .input(
            &pane,
            format!(
                "yes x | tr -d '
' | head -c {}; echo; echo FLOODDONE\n",
                bytes_wanted
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let t0 = Instant::now();
    let mut total = 0usize;
    let mut done = false;
    let mut text_tail = Vec::new();
    while !done {
        match tokio::time::timeout(std::time::Duration::from_secs(30), outputs.recv()).await {
            Ok(Some(chunk)) => {
                if chunk.pane != id {
                    continue;
                }
                let Some(bytes) = chunk.bytes() else {
                    continue;
                };
                total += bytes.len();
                text_tail.extend_from_slice(&bytes);
                if text_tail.len() > 64 {
                    let n = text_tail.len() - 64;
                    text_tail.drain(..n);
                }
                if total >= bytes_wanted {
                    done = true;
                }
            }
            _ => break,
        }
    }
    let dt = t0.elapsed();
    println!(
        "MUX_STREAM: {} bytes in {:?} = {:.1} MB/s",
        total,
        dt,
        total as f64 / dt.as_secs_f64() / 1e6
    );
}

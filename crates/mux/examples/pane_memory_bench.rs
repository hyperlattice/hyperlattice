use hl_mux::client::MuxClient;
use hl_mux::wire::{Request, Response, SpawnRequest};
use std::path::PathBuf;
use std::time::Duration;

fn shell_spawn(stream_output: bool) -> SpawnRequest {
    SpawnRequest {
        argv: vec!["/bin/bash".into()],
        cwd: None,
        keep_open: true,
        resume: false,
        shell: None,
        shell_none: true,
        interactive: false,
        env: Vec::new(),
        label: None,
        scrollback: Some(0),
        rows: Some(24),
        cols: Some(80),
        stream_output,
    }
}

async fn connect(root: &std::path::Path) -> MuxClient {
    for _ in 0..100 {
        if let Ok(client) = MuxClient::connect_root(root, false).await {
            return client;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("mux server did not start");
}

fn server_executable() -> PathBuf {
    if let Some(path) = std::env::var_os("HYPERLATTICE_MUX_SERVER") {
        return PathBuf::from(path);
    }
    let executable = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join(if cfg!(windows) {
            "hyperlattice-mux-server.exe"
        } else {
            "hyperlattice-mux-server"
        });
    assert!(
        executable.exists(),
        "hyperlattice-mux-server is missing at {}; build it first or set HYPERLATTICE_MUX_SERVER",
        executable.display()
    );
    executable
}

fn process_memory(pid: u32) -> u64 {
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .parse::<u64>()
        .unwrap()
        * 1024
}

#[tokio::main]
async fn main() {
    let panes = std::env::args()
        .nth(1)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(100)
        .max(2);
    let stream_output = std::env::args()
        .nth(2)
        .is_some_and(|value| value == "stream");
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    let mut server = std::process::Command::new(server_executable())
        .arg("--root")
        .arg(&root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let client = connect(&root).await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: None,
            window_label: None,
            spawn: shell_spawn(stream_output),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let before = process_memory(server.id());
    for _ in 1..panes {
        let Response::CreatedPane(_) = client
            .request(Request::CreatePane {
                session: Some(session.clone()),
                window: None,
                anchor: None,
                direction: None,
                ratio: 50,
                new_window: false,
                focus: false,
                spawn: shell_spawn(stream_output),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let after = process_memory(server.id());
    let measured = panes.saturating_sub(1).max(1) as u64;
    let delta = after.saturating_sub(before);
    println!(
        "panes={panes} stream={stream_output} before={before}B after={after}B delta={delta}B per-added-pane={}B",
        delta / measured
    );
    if std::env::var_os("HL_MEMORY_PAUSE").is_some() {
        eprintln!("server-pid={}", server.id());
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
    let _ = server.kill();
    let _ = server.wait();
}

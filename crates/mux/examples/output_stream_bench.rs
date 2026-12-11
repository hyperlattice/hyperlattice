use hl_mux::client::MuxClient;
use hl_mux::model::PaneId;
use hl_mux::server::run_server;
use hl_mux::wire::{Request, Response, SpawnRequest};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn write_command(bytes: usize, mode: &str) -> String {
    if mode == "bulk" {
        let writes = bytes.div_ceil(8192);
        format!("python3 -c 'import os; b=b\"x\"*8192; [os.write(1,b) for _ in range({writes})]'\n")
    } else {
        format!(
            "python3 -c 'import os; n={bytes}; c=b\"x\\n\"*4096; [(lambda r: os.write(1,c[:r] if r<len(c) else c))(n-i) for i in range(0,n,len(c))]'\n"
        )
    }
}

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
        client_terminal: stream_output,
    }
}

async fn connect(root: &Path) -> MuxClient {
    for _ in 0..100 {
        if let Ok(client) = MuxClient::connect_root(root, false).await {
            return client;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("mux server did not start");
}

async fn spawn_shell(client: &MuxClient, stream_output: bool) -> (String, PaneId) {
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
    (created.session_id.to_string(), created.pane_ids[0].clone())
}

async fn close(client: &MuxClient, session: String) {
    let _ = client
        .request(Request::KillSessions {
            targets: vec![session],
        })
        .await;
}

async fn measure_parse_only(client: &MuxClient, bytes: usize, mode: &str) -> Duration {
    let (session, pane) = spawn_shell(client, false).await;
    let command = write_command(bytes, mode);
    tokio::time::sleep(Duration::from_millis(150)).await;
    let started = Instant::now();
    client.input(&pane, command.as_bytes()).await.unwrap();
    loop {
        let Response::Pane(info) = client
            .request(Request::InspectPane {
                target: pane.to_string(),
                session: Some(session.clone()),
                since_revision: None,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        if info.output_bytes >= bytes as u64 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let elapsed = started.elapsed();
    close(client, session).await;
    elapsed
}

async fn measure_stream(
    client: &MuxClient,
    stream_client: &MuxClient,
    bytes: usize,
    mode: &str,
) -> (Duration, usize) {
    let mut outputs = stream_client.outputs();
    let (session, pane) = spawn_shell(stream_client, true).await;
    let pane_id = pane.to_string();
    let command = write_command(bytes, mode);
    tokio::time::sleep(Duration::from_millis(150)).await;
    let started = Instant::now();
    client.input(&pane, command.as_bytes()).await.unwrap();
    let mut received = 0usize;
    let mut chunks = 0usize;
    while received < bytes {
        let Some((id, output)) = tokio::time::timeout(Duration::from_secs(2), outputs.recv())
            .await
            .expect("timed out waiting for output chunk")
        else {
            panic!("output stream ended early after {received} bytes");
        };
        if id != pane_id || output.is_empty() {
            continue;
        }
        received += output.len();
        chunks += 1;
    }
    let elapsed = started.elapsed();
    close(client, session).await;
    (elapsed, chunks)
}

fn measure_direct(bytes: usize, mode: &str) -> Duration {
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut reader = pty.master.try_clone_reader().unwrap();
    let mut writer = pty.master.take_writer().unwrap();
    let mut command = CommandBuilder::new("/bin/bash");
    command.env("TERM", "xterm-256color");
    let mut child = pty.slave.spawn_command(command).unwrap();
    drop(pty.slave);
    let input = write_command(bytes, mode);
    std::thread::sleep(Duration::from_millis(150));
    writer.write_all(input.as_bytes()).unwrap();
    writer.flush().unwrap();
    let started = Instant::now();
    let mut parser = vt100::Parser::new(24, 80, 0);
    let mut received = 0usize;
    let mut buffer = vec![0_u8; 32 * 1024];
    while received < bytes {
        let count = reader.read(&mut buffer).unwrap();
        if count == 0 {
            break;
        }
        parser.process(&buffer[..count]);
        received += count;
    }
    let elapsed = started.elapsed();
    let _ = child.kill();
    elapsed
}

async fn server_memory(client: &MuxClient) -> u64 {
    let Response::ServerStatus(status) = client.request(Request::ServerStatus).await.unwrap()
    else {
        panic!("unexpected response");
    };
    status.memory_bytes.unwrap_or(0)
}

async fn measure_memory_server(client_terminal: bool, panes: usize) -> (u64, u64) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    let server = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("memory-server")
        .arg(&root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let client = connect(&root).await;
    let before = server_memory(&client).await;
    let mut sessions = Vec::new();
    for _ in 0..panes {
        let mut spawn = shell_spawn(false);
        spawn.client_terminal = client_terminal;
        let Response::CreatedSession(created) = client
            .request(Request::NewSession {
                label: None,
                window_label: None,
                spawn,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        sessions.push(created.session_id.to_string());
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    let after = server_memory(&client).await;
    for session in sessions {
        close(&client, session).await;
    }
    let mut server = server;
    let _ = server.kill();
    let _ = server.wait();
    (before, after)
}

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some("memory-server") {
        let root = PathBuf::from(args.next().expect("memory server root"));
        run_server(root, 1000).await.unwrap();
        return;
    }
    let bytes = std::env::args()
        .nth(1)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(16 * 1024 * 1024);
    let mode = std::env::args().nth(2).unwrap_or_else(|| "lines".into());
    if mode == "memory" {
        let panes = bytes.max(1);
        let (normal_before, normal_after) = measure_memory_server(false, panes).await;
        let (client_before, client_after) = measure_memory_server(true, panes).await;
        println!("panes={panes} mode=memory");
        println!(
            "server-terminal-before={normal_before}B after={normal_after}B delta={}B per-pane={}B",
            normal_after.saturating_sub(normal_before),
            normal_after.saturating_sub(normal_before) / panes as u64
        );
        println!(
            "client-terminal-before={client_before}B after={client_after}B delta={}B per-pane={}B",
            client_after.saturating_sub(client_before),
            client_after.saturating_sub(client_before) / panes as u64
        );
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root: PathBuf = temp.path().to_path_buf();
    tokio::spawn(run_server(root.clone(), 1000));
    let client = connect(&root).await;
    let direct = measure_direct(bytes, &mode);
    let parse = measure_parse_only(&client, bytes, &mode).await;
    let stream_client = connect(&root).await;
    let (stream, stream_chunks) = measure_stream(&client, &stream_client, bytes, &mode).await;
    let Response::ServerStatus(status) = client.request(Request::ServerStatus).await.unwrap()
    else {
        panic!("unexpected response");
    };
    println!("bytes={bytes} mode={mode}");
    println!(
        "direct={direct:?} throughput={:.1}MiB/s",
        bytes as f64 / 1024.0 / 1024.0 / direct.as_secs_f64()
    );
    println!(
        "parse-only={parse:?} throughput={:.1}MiB/s",
        bytes as f64 / 1024.0 / 1024.0 / parse.as_secs_f64()
    );
    println!(
        "stream={stream:?} chunks={stream_chunks} throughput={:.1}MiB/s overhead={:.2}x",
        bytes as f64 / 1024.0 / 1024.0 / stream.as_secs_f64(),
        stream.as_secs_f64() / parse.as_secs_f64()
    );
    println!("server-rss={}B", status.memory_bytes.unwrap_or(0));
}

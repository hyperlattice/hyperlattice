use base64::Engine as _;
use hl_mux::client::MuxClient;
use hl_mux::model::CaptureFormat;
use hl_mux::server::run_server;
use hl_mux::wire::{Request, Response, SpawnRequest};
use std::time::{Duration, Instant};

fn output_spawn(scrollback: usize, lines: usize, burst: bool, stream_output: bool) -> SpawnRequest {
    let script = if burst {
        format!(
            "import sys,termios;fd=sys.stdin.fileno();attrs=termios.tcgetattr(fd);attrs[3]&=~termios.ECHO;termios.tcsetattr(fd,termios.TCSANOW,attrs);sys.stdout.write('READY\\n');sys.stdout.flush();sys.stdin.read(1);sys.stdout.write('streaming benchmark output line \\n'*{lines});sys.stdout.write('STREAM_BENCH' '_DONE\\n')"
        )
    } else {
        format!(
            "import sys,termios;fd=sys.stdin.fileno();attrs=termios.tcgetattr(fd);attrs[3]&=~termios.ECHO;termios.tcsetattr(fd,termios.TCSANOW,attrs);sys.stdout.write('READY\\n');sys.stdout.flush();sys.stdin.read(1);[print('streaming benchmark output line', flush=True) for _ in range({lines})];print('STREAM_BENCH' '_DONE', flush=True)"
        )
    };
    SpawnRequest {
        argv: vec!["python3".into(), "-c".into(), script],
        cwd: None,
        keep_open: true,
        resume: false,
        shell: None,
        shell_none: true,
        interactive: false,
        env: Vec::new(),
        label: None,
        scrollback: Some(scrollback),
        rows: None,
        cols: None,
        stream_output,
    }
}

async fn create_pane(
    client: &MuxClient,
    label: &str,
    spawn: SpawnRequest,
) -> (String, hl_mux::model::PaneId) {
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some(label.into()),
            window_label: None,
            spawn,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    (created.session_id.to_string(), created.pane_ids[0].clone())
}

async fn capture(
    client: &MuxClient,
    pane: &hl_mux::model::PaneId,
    session: &str,
    since_revision: Option<String>,
) -> hl_mux::wire::CaptureResult {
    let Response::Capture(capture) = client
        .request(Request::Capture {
            pane: Some(pane.to_string()),
            session: Some(session.into()),
            window: None,
            format: CaptureFormat::Text,
            trim: true,
            unwrap: true,
            since_revision,
            lines: None,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    capture
}

struct Round {
    elapsed: Duration,
    memory_bytes: usize,
    frames: usize,
    output_bytes: usize,
}

async fn streaming_round(client: &MuxClient, lines: usize, marker: &str, burst: bool) -> Round {
    let mut outputs = client.outputs();
    let spawn = output_spawn(lines + 128, lines, burst, true);
    let (session, pane) = create_pane(client, "stream-bench", spawn).await;
    let pane_name = pane.to_string();
    let mut ready = Vec::new();
    loop {
        let Some(chunk) = outputs.recv().await else {
            panic!("output stream closed before ready");
        };
        if chunk.pane == pane_name && !chunk.bytes.is_empty() {
            ready.extend_from_slice(&chunk.bytes);
            if String::from_utf8_lossy(&ready).contains("READY") {
                break;
            }
        }
    }
    client.input(&pane, b"x\n").await.unwrap();
    let started = Instant::now();
    let mut output = Vec::new();
    let mut memory_bytes = 0usize;
    let mut frames = 0usize;
    let elapsed = loop {
        let Some(chunk) = outputs.recv().await else {
            panic!("output stream closed");
        };
        if chunk.pane != pane_name || chunk.bytes.is_empty() {
            continue;
        }
        frames += 1;
        memory_bytes += chunk.wire_bytes;
        output.extend_from_slice(&chunk.bytes);
        if String::from_utf8_lossy(&output).contains(marker) {
            break started.elapsed();
        }
    };
    let _ = client
        .request(Request::KillSessions {
            targets: vec![session],
        })
        .await;
    Round {
        elapsed,
        memory_bytes,
        frames,
        output_bytes: output.len(),
    }
}

async fn polling_round(
    client: &MuxClient,
    lines: usize,
    marker: &str,
    interval: Duration,
    burst: bool,
) -> Round {
    let spawn = output_spawn(lines + 128, lines, burst, false);
    let (session, pane) = create_pane(client, "poll-bench", spawn).await;
    let mut revision = None;
    loop {
        let capture = capture(client, &pane, &session, revision.clone()).await;
        if !capture.unchanged {
            revision = Some(capture.revision.clone());
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(&capture.bytes_base64)
                .unwrap();
            if String::from_utf8_lossy(&decoded).contains("READY") {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    client.input(&pane, b"x\n").await.unwrap();
    let started = Instant::now();
    let mut memory_bytes = 0usize;
    let mut frames = 0usize;
    let mut output_bytes = None;
    let elapsed = loop {
        let capture = capture(client, &pane, &session, revision.clone()).await;
        if !capture.unchanged {
            frames += 1;
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(&capture.bytes_base64)
                .unwrap();
            memory_bytes += capture.bytes_base64.len() + decoded.len();
            output_bytes.replace(decoded.len());
            if String::from_utf8_lossy(&decoded).contains(marker) {
                break started.elapsed();
            }
            revision = Some(capture.revision);
        }
        tokio::time::sleep(interval).await;
    };
    let _ = client
        .request(Request::KillSessions {
            targets: vec![session],
        })
        .await;
    Round {
        elapsed,
        memory_bytes,
        frames,
        output_bytes: output_bytes.unwrap_or_default(),
    }
}

#[tokio::main]
async fn main() {
    let lines = std::env::args()
        .nth(1)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(4096);
    let interval_ms = std::env::args()
        .nth(2)
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(16);
    let burst = std::env::args().nth(3).is_some_and(|mode| mode == "burst");
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    tokio::spawn(run_server(root.clone(), lines + 256));
    let client = loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            break client;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let marker = "STREAM_BENCH_DONE".to_owned();
    let streamed = streaming_round(&client, lines, &marker, burst).await;
    let polled = polling_round(
        &client,
        lines,
        &marker,
        Duration::from_millis(interval_ms),
        burst,
    )
    .await;
    println!(
        "lines={lines} poll-interval={interval_ms}ms mode={}",
        if burst { "burst" } else { "loop" }
    );
    println!(
        "completion-latency stream={:?} poll={:?} speedup={:.1}x",
        streamed.elapsed,
        polled.elapsed,
        polled.elapsed.as_secs_f64() / streamed.elapsed.as_secs_f64()
    );
    println!(
        "client-transfer-memory stream={}B poll={}B reduction={:.1}x",
        streamed.memory_bytes,
        polled.memory_bytes,
        polled.memory_bytes as f64 / streamed.memory_bytes.max(1) as f64
    );
    println!(
        "frames stream={} poll-captures={} output-bytes stream={} poll-final-capture={}",
        streamed.frames, polled.frames, streamed.output_bytes, polled.output_bytes
    );
}

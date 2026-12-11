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
        if chunk.pane == pane_name && !chunk.is_empty() {
            ready.extend_from_slice(&chunk.bytes().unwrap());
            if String::from_utf8_lossy(&ready).contains("READY") {
                break;
            }
        }
    }
    client.input(&pane, b"x\n").await.unwrap();
    let started = Instant::now();
    let mut tail = Vec::with_capacity(128);
    let mut output_bytes = 0usize;
    let mut memory_bytes = 0usize;
    let mut frames = 0usize;
    let elapsed = loop {
        let Some(chunk) = outputs.recv().await else {
            panic!("output stream closed");
        };
        if chunk.pane != pane_name || chunk.is_empty() {
            continue;
        }
        frames += 1;
        memory_bytes += chunk.wire_bytes;
        if std::env::var_os("HL_STREAM_BENCH_TRACE").is_some() {
            eprintln!(
                "chunk t={:?} offset={:?} len={} wire={}",
                started.elapsed(),
                chunk.offset,
                chunk.len(),
                chunk.wire_bytes
            );
        }
        output_bytes += chunk.len();
        tail.extend_from_slice(&chunk.bytes().unwrap());
        if tail.len() > 128 {
            let extra = tail.len() - 128;
            tail.drain(..extra);
        }
        if String::from_utf8_lossy(&tail).contains(marker) {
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
        output_bytes,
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

async fn wait_for_capture_text(
    client: &MuxClient,
    pane: &hl_mux::model::PaneId,
    session: &str,
    marker: &str,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let capture = capture(client, pane, session, None).await;
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&capture.bytes_base64)
            .unwrap();
        if String::from_utf8_lossy(&decoded).contains(marker) {
            return;
        }
        assert!(Instant::now() < deadline, "missing capture text {marker}");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

async fn stream_baseline_round(
    client: &MuxClient,
    lines: usize,
    marker: &str,
) -> (usize, usize, usize, usize) {
    let spawn = output_spawn(lines + 128, lines, true, false);
    let (session, pane) = create_pane(client, "baseline-bench", spawn).await;
    wait_for_capture_text(client, &pane, &session, "READY").await;
    client.input(&pane, b"x\n").await.unwrap();
    wait_for_capture_text(client, &pane, &session, marker).await;

    let mut widths = Vec::new();
    let mut compressed_wire = 0usize;
    let mut compressed_bytes = 0usize;
    let mut decompressed_bytes = 0usize;
    for compressed in [false, true] {
        let Response::Capture(baseline) = client
            .request(Request::StreamPane {
                pane: pane.to_string(),
                session: Some(session.clone()),
                compressed,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        let encoded = base64::engine::general_purpose::STANDARD
            .decode(&baseline.bytes_base64)
            .unwrap();
        if compressed {
            assert!(baseline.compressed);
            compressed_wire = baseline.bytes_base64.len();
            compressed_bytes = encoded.len();
            decompressed_bytes = lz4_flex::block::decompress_size_prepended(&encoded)
                .unwrap()
                .len();
        } else {
            assert!(!baseline.compressed);
            widths.push(baseline.bytes_base64.len());
        }
    }
    let _ = client
        .request(Request::KillSessions {
            targets: vec![session],
        })
        .await;
    (
        widths[0],
        compressed_wire,
        compressed_bytes,
        decompressed_bytes,
    )
}

async fn congested_queue_round(client: &MuxClient, lines: usize) -> (usize, usize, usize) {
    let mut outputs = client.outputs();
    let spawn = output_spawn(lines + 128, lines, true, true);
    let (session, pane) = create_pane(client, "congestion-bench", spawn).await;
    let pane_name = pane.to_string();
    loop {
        let Some(chunk) = outputs.recv().await else {
            panic!("output stream closed before ready");
        };
        if chunk.pane == pane_name
            && !chunk.is_empty()
            && chunk
                .bytes()
                .is_some_and(|bytes| String::from_utf8_lossy(&bytes).contains("READY"))
        {
            break;
        }
    }
    client.input(&pane, b"x\n").await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;

    let mut frames = 0usize;
    let mut queued_uncompressed = 0usize;
    let mut queued_wire = 0usize;
    while let Ok(chunk) = outputs.try_recv() {
        if chunk.pane != pane_name || chunk.is_empty() {
            continue;
        }
        frames += 1;
        queued_uncompressed += chunk.len();
        queued_wire += chunk.wire_bytes;
    }
    let _ = client
        .request(Request::KillSessions {
            targets: vec![session],
        })
        .await;
    (frames, queued_uncompressed, queued_wire)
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
    let (raw_baseline, compressed_baseline, compressed_bytes, decompressed_bytes) =
        stream_baseline_round(&client, lines, &marker).await;
    let (congested_frames, congested_uncompressed, congested_wire) =
        congested_queue_round(&client, lines * 4).await;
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
        "resync-baseline raw-wire={}B compressed-wire={}B reduction={:.1}x compressed-bytes={}B decompressed={}B",
        raw_baseline,
        compressed_baseline,
        raw_baseline as f64 / compressed_baseline.max(1) as f64,
        compressed_bytes,
        decompressed_bytes
    );
    println!(
        "congested-queue frames={} uncompressed={}B resident-wire={}B reduction={:.1}x",
        congested_frames,
        congested_uncompressed,
        congested_wire,
        congested_uncompressed as f64 / congested_wire.max(1) as f64
    );
    println!(
        "frames stream={} poll-captures={} output-bytes stream={} poll-final-capture={}",
        streamed.frames, polled.frames, streamed.output_bytes, polled.output_bytes
    );
}

use base64::Engine as _;
use hl_mux::client::MuxClient;
use hl_mux::model::CaptureFormat;
use hl_mux::server::{ServerFile, run_server};
use hl_mux::wire::{Request, Response, SpawnRequest};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn output_spawn(
    scrollback: usize,
    lines: usize,
    burst: bool,
    stream_output: bool,
    mixed: bool,
) -> SpawnRequest {
    let repetitive = "'streaming benchmark output line \\n'*{lines}";
    let mixed_logs = "''.join('worker-%02d request id=%08x duration=%dms status=%s\\n' % (i%32,(i*1103515245+12345)&0xffffffff,8+i%97,'retry' if i%11==0 else 'ok') for i in range({lines}))";
    let repetitive_loop =
        "[print('streaming benchmark output line', flush=True) for _ in range({lines})]";
    let mixed_loop = "[print('worker-%02d request id=%08x duration=%dms status=%s' % (i%32,(i*1103515245+12345)&0xffffffff,8+i%97,'retry' if i%11==0 else 'ok'), flush=True) for i in range({lines})]";
    let output = match (burst, mixed) {
        (true, false) => repetitive,
        (true, true) => mixed_logs,
        (false, false) => repetitive_loop,
        (false, true) => mixed_loop,
    }
    .replace("{lines}", &lines.to_string());
    let script = if burst {
        format!(
            "import sys,termios;fd=sys.stdin.fileno();attrs=termios.tcgetattr(fd);attrs[3]&=~termios.ECHO;termios.tcsetattr(fd,termios.TCSANOW,attrs);sys.stdout.write('READY\\n');sys.stdout.flush();sys.stdin.read(1);sys.stdout.write({output});sys.stdout.write('STREAM_BENCH' '_DONE\\n')"
        )
    } else {
        format!(
            "import sys,termios;fd=sys.stdin.fileno();attrs=termios.tcgetattr(fd);attrs[3]&=~termios.ECHO;termios.tcsetattr(fd,termios.TCSANOW,attrs);sys.stdout.write('READY\\n');sys.stdout.flush();sys.stdin.read(1);{output};print('STREAM_BENCH' '_DONE', flush=True)"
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

async fn streaming_round(
    client: &MuxClient,
    lines: usize,
    marker: &str,
    burst: bool,
    mixed: bool,
) -> Round {
    let mut outputs = client.outputs();
    let spawn = output_spawn(lines + 128, lines, burst, true, mixed);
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
    mixed: bool,
) -> Round {
    let spawn = output_spawn(lines + 128, lines, burst, false, mixed);
    let (session, pane) = create_pane(client, "poll-bench", spawn).await;
    let mut revision = None;
    loop {
        let capture = capture(client, &pane, &session, revision.clone()).await;
        if !capture.unchanged {
            revision = Some(capture.revision.clone());
            let decoded = capture.decode_bytes().unwrap();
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
            let decoded = capture.decode_bytes().unwrap();
            memory_bytes += capture.transport_len() + decoded.len();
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
        let decoded = capture.decode_bytes().unwrap();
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
    mixed: bool,
) -> (usize, usize, usize, usize, Vec<(u64, usize, usize)>) {
    let spawn = output_spawn(lines + 128, lines, true, true, mixed);
    let (session, pane) = create_pane(client, "baseline-bench", spawn).await;
    wait_for_capture_text(client, &pane, &session, "READY").await;
    client.input(&pane, b"x\n").await.unwrap();
    wait_for_capture_text(client, &pane, &session, marker).await;

    let mut widths = Vec::new();
    let mut compressed_wire = 0usize;
    let mut compressed_bytes = 0usize;
    let mut decompressed_bytes = 0usize;
    let mut output_offset = 0u64;
    for compressed in [false, true] {
        let Response::Capture(baseline) = client
            .request(Request::StreamPane {
                pane: pane.to_string(),
                session: Some(session.clone()),
                rows: None,
                cols: None,
                compressed,
                since_output_offset: None,
                after: None,
                require_unwatched: false,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        let encoded_len = baseline
            .binary_bytes
            .as_ref()
            .map(|bytes| bytes.len())
            .unwrap_or_else(|| {
                base64::engine::general_purpose::STANDARD
                    .decode(&baseline.bytes_base64)
                    .unwrap()
                    .len()
            });
        let transport_len = if baseline.binary {
            encoded_len + 13
        } else {
            baseline.bytes_base64.len()
        };
        if compressed {
            assert!(matches!(baseline.encoding.as_deref(), Some("lz4" | "zstd")));
            compressed_wire = transport_len;
            compressed_bytes = encoded_len;
            decompressed_bytes = baseline.decode_bytes().unwrap().len();
            output_offset = baseline.output_offset.unwrap();
        } else {
            assert!(baseline.encoding.is_none());
            widths.push(transport_len);
        }
    }
    let mut catchups = Vec::new();
    for catchup_gap in [1024, 4096, 16384, 65536] {
        let catchup_gap = catchup_gap.min(output_offset.saturating_sub(1)).max(1);
        let Response::Capture(catchup) = client
            .request(Request::StreamPane {
                pane: pane.to_string(),
                session: Some(session.clone()),
                rows: None,
                cols: None,
                compressed: true,
                since_output_offset: Some(output_offset - catchup_gap),
                after: None,
                require_unwatched: false,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        assert!(catchup.output_delta, "catch-up was not incremental");
        catchups.push((
            catchup_gap,
            catchup.transport_len(),
            catchup.decode_bytes().unwrap().len(),
        ));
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
        catchups,
    )
}

async fn congested_queue_round(
    client: &MuxClient,
    lines: usize,
    mixed: bool,
) -> (usize, usize, usize) {
    let mut outputs = client.outputs();
    let spawn = output_spawn(lines + 128, lines, true, true, mixed);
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

async fn proxy_pipe(
    mut reader: tokio::net::tcp::OwnedReadHalf,
    mut writer: tokio::net::tcp::OwnedWriteHalf,
    latency: Duration,
    rate_bytes: Option<u64>,
) {
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<(Instant, Vec<u8>)>();
    tokio::spawn(async move {
        let mut bytes = vec![0_u8; 16 * 1024];
        while let Ok(count) = reader.read(&mut bytes).await {
            if count == 0
                || sender
                    .send((Instant::now(), bytes[..count].to_vec()))
                    .is_err()
            {
                break;
            }
        }
    });
    let mut transferred = 0u64;
    let started = Instant::now();
    while let Some((read_at, bytes)) = receiver.recv().await {
        let remaining = latency.saturating_sub(read_at.elapsed());
        if !remaining.is_zero() {
            tokio::time::sleep(remaining).await;
        }
        if writer.write_all(&bytes).await.is_err() {
            break;
        }
        if let Some(rate) = rate_bytes {
            transferred += bytes.len() as u64;
            let target = Duration::from_secs_f64(transferred as f64 / rate as f64);
            let elapsed = started.elapsed();
            if target > elapsed {
                tokio::time::sleep(target - elapsed).await;
            }
        }
    }
    let _ = writer.shutdown().await;
}

async fn install_network_proxy(root: &std::path::Path, latency: Duration, rate_bytes: Option<u64>) {
    let file: ServerFile =
        serde_json::from_slice(&std::fs::read(root.join("server.json")).unwrap()).unwrap();
    let upstream = file.endpoint.strip_prefix("tcp://").unwrap().to_owned();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((client, _)) = listener.accept().await else {
                break;
            };
            let upstream = upstream.clone();
            tokio::spawn(async move {
                let Ok(server) = tokio::net::TcpStream::connect(upstream).await else {
                    return;
                };
                let (client_read, client_write) = client.into_split();
                let (server_read, server_write) = server.into_split();
                tokio::spawn(proxy_pipe(client_read, server_write, latency, rate_bytes));
                tokio::spawn(proxy_pipe(server_read, client_write, latency, rate_bytes));
            });
        }
    });
    let mut proxied = file;
    proxied.endpoint = format!("tcp://{address}");
    std::fs::write(
        root.join("server.json"),
        serde_json::to_vec_pretty(&proxied).unwrap(),
    )
    .unwrap();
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
    let mode = std::env::args().nth(3).unwrap_or_default();
    let burst = mode.contains("burst");
    let mixed = mode.contains("mixed");
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    tokio::spawn(run_server(root.clone(), lines + 256));
    let latency_ms = std::env::var("HL_STREAM_BENCH_LATENCY_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    let rate_bytes = std::env::var("HL_STREAM_BENCH_RATE_BYTES")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|rate| *rate > 0);
    if latency_ms > 0 || rate_bytes.is_some() {
        for _ in 0..100 {
            if root.join("server.json").exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        install_network_proxy(&root, Duration::from_millis(latency_ms), rate_bytes).await;
    }
    let client = loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            break client;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let marker = "STREAM_BENCH_DONE".to_owned();
    let streamed = streaming_round(&client, lines, &marker, burst, mixed).await;
    let polled = polling_round(
        &client,
        lines,
        &marker,
        Duration::from_millis(interval_ms),
        burst,
        mixed,
    )
    .await;
    let (raw_baseline, compressed_baseline, compressed_bytes, decompressed_bytes, catchups) =
        stream_baseline_round(&client, lines, &marker, mixed).await;
    let (congested_frames, congested_uncompressed, congested_wire) =
        congested_queue_round(&client, lines * 4, mixed).await;
    println!(
        "lines={lines} poll-interval={interval_ms}ms mode={} network={}",
        if mode.is_empty() {
            "loop"
        } else {
            mode.as_str()
        },
        if latency_ms > 0 || rate_bytes.is_some() {
            format!(
                "latency={latency_ms}ms rate={}B/s",
                rate_bytes
                    .map(|rate| rate.to_string())
                    .unwrap_or_else(|| "unlimited".into())
            )
        } else {
            "local".into()
        }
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
    for (catchup_gap, incremental_wire, incremental_bytes) in catchups {
        println!(
            "incremental-catchup gap={}B full-wire={}B delta-wire={}B reduction={:.1}x decoded={}B",
            catchup_gap,
            compressed_baseline,
            incremental_wire,
            compressed_baseline as f64 / incremental_wire.max(1) as f64,
            incremental_bytes
        );
    }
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

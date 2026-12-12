use hl_mux::client::MuxClient;
use hl_mux::server::run_server;
use hl_mux::wire::{CaptureResult, Request, Response, SpawnRequest};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use std::alloc::System;
use std::time::{Duration, Instant};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

fn spawn_request(scrollback: usize, output_path: &std::path::Path) -> SpawnRequest {
    SpawnRequest {
        argv: vec![
            "/bin/bash".into(),
            "-c".into(),
            format!(
                "cat '{}'; printf 'READY-MARKER\\n'; sleep 30",
                output_path.display()
            ),
        ],
        cwd: None,
        keep_open: false,
        shell: None,
        shell_none: true,
        interactive: false,
        env: Vec::new(),
        label: None,
        scrollback: Some(scrollback),
        rows: None,
        cols: None,
        stream_output: true,
        resume: false,
    }
}

async fn stream(
    client: &MuxClient,
    pane: &str,
    session: &str,
    after: Option<u64>,
) -> (Duration, CaptureResult, usize) {
    let started = Instant::now();
    let Response::Capture(result) = client
        .request(Request::StreamPane {
            pane: pane.into(),
            session: Some(session.into()),
            rows: None,
            cols: None,
            compressed: true,
            since_output_offset: None,
            after,
            require_unwatched: false,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let decoded = result.decode_bytes_shared().unwrap();
    let logical_bytes = decoded.len();
    std::hint::black_box(decoded);
    (started.elapsed(), result, logical_bytes)
}

fn median_duration(mut values: Vec<Duration>) -> Duration {
    values.sort();
    values[values.len() / 2]
}

fn parser_memory_bytes(scrollback: usize, output: &[u8]) -> usize {
    let region = Region::new(&INSTRUMENTED_SYSTEM);
    let mut parser = vt100::Parser::new(24, 80, scrollback);
    parser.process(output);
    let stats = region.change();
    std::hint::black_box(parser.screen().contents());
    (stats.bytes_allocated as isize + stats.bytes_reallocated - stats.bytes_deallocated as isize)
        .max(0) as usize
}

#[tokio::main]
async fn main() {
    let rounds = std::env::args()
        .nth(1)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(30)
        .max(1);
    let missed_bytes = std::env::args()
        .nth(2)
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(1024);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    tokio::spawn(run_server(root.clone(), 2000));
    let client = loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            break client;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };

    let mut parser_output = Vec::new();
    for line in 1..=2400 {
        parser_output
            .extend_from_slice(format!("line-{line:04}-abcdefghijklmnopqrstuvwxyz\n").as_bytes());
    }
    let output_file = root.join("bench-output.txt");
    std::fs::write(&output_file, &parser_output).unwrap();
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("stream-resume-bench".into()),
            window_label: None,
            spawn: spawn_request(2000, &output_file),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let pane = created.pane_ids[0].to_string();
    let session = created.session_id.to_string();

    let deadline = Instant::now() + Duration::from_secs(10);
    let position = loop {
        let (_, baseline, _) = stream(&client, &pane, &session, None).await;
        let decoded = baseline.decode_bytes_shared().unwrap();
        if String::from_utf8_lossy(&decoded).contains("READY-MARKER") {
            break baseline.output_offset.unwrap();
        }
        assert!(
            Instant::now() < deadline,
            "bench shell did not finish output"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert!(position > missed_bytes);
    let after = position - missed_bytes;

    assert!(matches!(
        client.request(Request::Ping).await.unwrap(),
        Response::Pong
    ));
    let mut ping_floor = Duration::MAX;
    for _ in 0..rounds {
        let started = Instant::now();
        assert!(matches!(
            client.request(Request::Ping).await.unwrap(),
            Response::Pong
        ));
        ping_floor = ping_floor.min(started.elapsed());
    }

    let memory_0 = parser_memory_bytes(0, &parser_output);
    let memory_2000 = parser_memory_bytes(2000, &parser_output);
    let journal_len = parser_output.len().min(64 * 1024);
    let journal_sample = &parser_output[parser_output.len() - journal_len..];
    let journal_compressed = journal_sample
        .chunks(4096)
        .map(|chunk| {
            zstd::bulk::compress(chunk, 1)
                .map(|bytes| bytes.len().min(chunk.len()))
                .unwrap_or(chunk.len())
        })
        .sum::<usize>();

    let mut capture_times = Vec::with_capacity(rounds);
    let mut resume_times = Vec::with_capacity(rounds);
    let mut capture_bytes = 0usize;
    let mut capture_wire_bytes = 0usize;
    let mut resume_bytes = 0usize;
    let mut resume_wire_bytes = 0usize;
    for _ in 0..rounds {
        let (elapsed, result, bytes) = stream(&client, &pane, &session, None).await;
        assert!(!result.resumed);
        capture_times.push(elapsed);
        capture_bytes += bytes;
        capture_wire_bytes += result.transport_len();
    }
    for _ in 0..rounds {
        let (elapsed, result, bytes) = stream(&client, &pane, &session, Some(after)).await;
        assert!(result.resumed);
        assert_eq!(bytes as u64, result.output_offset.unwrap() - after);
        resume_times.push(elapsed);
        resume_bytes += bytes;
        resume_wire_bytes += result.transport_len();
    }

    let capture_median = median_duration(capture_times);
    let resume_median = median_duration(resume_times);
    println!("rounds={rounds} missed-bytes={missed_bytes} output-end={position}");
    println!("request-floor ping={ping_floor:?}");
    println!(
        "reconnect-latency capture={capture_median:?} exact-resume={resume_median:?} speedup={:.1}x request-floor-adjusted={:.1}x",
        capture_median.as_secs_f64() / resume_median.as_secs_f64(),
        capture_median.saturating_sub(ping_floor).as_secs_f64()
            / resume_median
                .saturating_sub(ping_floor)
                .as_secs_f64()
                .max(0.000001)
    );
    println!(
        "reconnect-logical-bytes capture={} exact-resume={} reduction={:.1}x",
        capture_bytes / rounds,
        resume_bytes / rounds,
        (capture_bytes / rounds) as f64 / (resume_bytes / rounds).max(1) as f64
    );
    println!(
        "reconnect-transport-bytes capture={} exact-resume={} reduction={:.1}x",
        capture_wire_bytes / rounds,
        resume_wire_bytes / rounds,
        (capture_wire_bytes / rounds) as f64 / (resume_wire_bytes / rounds).max(1) as f64
    );
    println!(
        "remote-scrollback-memory 2000-rows={}B 0-rows={}B reduction={:.1}x",
        memory_2000,
        memory_0,
        memory_2000 as f64 / memory_0.max(1) as f64
    );
    println!(
        "output-journal-memory logical={}B compressed-or-raw={}B reduction={:.1}x",
        journal_len,
        journal_compressed,
        journal_len as f64 / journal_compressed.max(1) as f64
    );
}

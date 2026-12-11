use hl_mux::client::MuxClient;
use hl_mux::server::{read_server_file, run_server};
use hl_mux::wire::{Request, Response, SpawnRequest};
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
) -> (Duration, usize, usize, bool) {
    let started = Instant::now();
    let Response::StreamPane(result) = client
        .request(Request::StreamPane {
            pane: pane.into(),
            session: Some(session.into()),
            after,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let decoded = result.decode_bytes_shared().unwrap();
    let logical_bytes = decoded.len();
    std::hint::black_box(decoded);
    let transport_bytes = result.encoded_payload_len();
    (
        started.elapsed(),
        logical_bytes,
        transport_bytes,
        result.resumed,
    )
}

fn warm_parser_interner() {
    let mut parser = vt100::Parser::new(24, 80, 0);
    parser.process(b"warmup \x1b[31mcolor\x1b[0m\n");
    std::hint::black_box(parser.screen().contents());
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
    async fn measure_ping_floor(client: &MuxClient, rounds: usize) -> Duration {
        assert!(matches!(
            client.request(Request::Ping).await.unwrap(),
            Response::Pong
        ));
        let mut floor = Duration::MAX;
        for _ in 0..rounds {
            let started = Instant::now();
            assert!(matches!(
                client.request(Request::Ping).await.unwrap(),
                Response::Pong
            ));
            floor = floor.min(started.elapsed());
        }
        floor
    }

    let ping_floor = measure_ping_floor(&client, rounds).await;
    let server_file = read_server_file(&root).unwrap();
    let tcp_client = MuxClient::connect(&server_file.endpoint, &server_file.token)
        .await
        .unwrap();
    let tcp_ping_floor = measure_ping_floor(&tcp_client, rounds).await;
    let mut parser_output = Vec::new();
    for line in 1..=2400 {
        parser_output
            .extend_from_slice(format!("line-{line:04}-abcdefghijklmnopqrstuvwxyz\n").as_bytes());
    }
    let output_file = root.join("bench-output.txt");
    std::fs::write(&output_file, &parser_output).unwrap();
    let mut outputs = client.outputs();
    let fill_started = Instant::now();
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

    let mut position = 0_u64;
    let mut output_frames = 0_usize;
    let mut text = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !text
        .windows(b"READY-MARKER".len())
        .any(|window| window == b"READY-MARKER")
    {
        assert!(
            Instant::now() < deadline,
            "bench shell did not finish output"
        );
        let (id, end, bytes) = tokio::time::timeout(Duration::from_secs(2), outputs.recv())
            .await
            .unwrap()
            .unwrap();
        if id != pane || bytes.is_empty() {
            continue;
        }
        position = end;
        output_frames += 1;
        text.extend_from_slice(&bytes);
        if text.len() > 4096 {
            let keep = text.split_off(text.len() - 1024);
            text = keep;
        }
    }
    assert!(position > missed_bytes);
    let after = position - missed_bytes;
    warm_parser_interner();
    let memory_0 = parser_memory_bytes(0, &parser_output);
    let journal_len = parser_output.len().min(64 * 1024);
    let journal_sample = &parser_output[parser_output.len() - journal_len..];
    let journal_compressed = journal_sample
        .chunks(4096)
        .map(|chunk| {
            zstd::bulk::compress(chunk, 1)
                .map(|bytes| bytes.len())
                .unwrap_or(chunk.len())
        })
        .sum::<usize>();
    let memory_2000 = parser_memory_bytes(2000, &parser_output);

    let mut capture_times = Vec::with_capacity(rounds);
    let mut resume_times = Vec::with_capacity(rounds);
    let mut capture_bytes = 0_usize;
    let mut capture_wire_bytes = 0_usize;
    let mut resume_bytes = 0_usize;
    let mut resume_wire_bytes = 0_usize;
    let mut replay_bytes = 0_usize;
    for _ in 0..rounds {
        let (elapsed, bytes, wire_bytes, resumed) = stream(&client, &pane, &session, None).await;
        assert!(!resumed);
        capture_times.push(elapsed);
        capture_bytes += bytes;
        capture_wire_bytes += wire_bytes;
    }
    for _ in 0..rounds {
        let (elapsed, bytes, wire_bytes, resumed) =
            stream(&client, &pane, &session, Some(after)).await;
        assert!(resumed);
        resume_times.push(elapsed);
        resume_bytes += bytes;
        resume_wire_bytes += wire_bytes;
        while let Ok((id, end, bytes)) = outputs.try_recv() {
            if id == pane && end > after && !bytes.is_empty() {
                replay_bytes += bytes.len();
            }
        }
    }
    println!(
        "rounds={rounds} missed-bytes={missed_bytes} output-end={position} fill-time={:?} frames={output_frames}",
        fill_started.elapsed()
    );
    println!("request-floor unix-ping={ping_floor:?} tcp-ping={tcp_ping_floor:?}");
    println!(
        "remote-scrollback-memory retained={}B active=0B total-parser 2000-rows={}B 0-rows={}B reduction={:.1}x",
        memory_2000.saturating_sub(memory_0),
        memory_2000,
        memory_0,
        memory_2000 as f64 / memory_0.max(1) as f64
    );
    let compressed_sample = zstd::bulk::compress(journal_sample, 1).unwrap();
    let mut decompress_floor = Duration::MAX;
    for _ in 0..rounds.min(100) {
        let started = Instant::now();
        std::hint::black_box(zstd::bulk::decompress(&compressed_sample, journal_len).unwrap());
        decompress_floor = decompress_floor.min(started.elapsed());
    }
    let mut compress_floor = Duration::MAX;
    for _ in 0..rounds.min(100) {
        let started = Instant::now();
        std::hint::black_box(zstd::bulk::compress(journal_sample, 1).unwrap());
        compress_floor = compress_floor.min(started.elapsed());
    }
    let mut parser_floor = Duration::MAX;
    for _ in 0..rounds.min(20) {
        let started = Instant::now();
        let mut parser = vt100::Parser::new(24, 80, 0);
        parser.process(&parser_output);
        std::hint::black_box(parser.screen().contents());
        parser_floor = parser_floor.min(started.elapsed());
    }
    println!(
        "vt100-parse-floor {}B={parser_floor:?}",
        parser_output.len()
    );
    println!("zstd-compress-floor {journal_len}B={compress_floor:?}");
    println!("zstd-decompress-floor {journal_len}B={decompress_floor:?}");
    println!(
        "remote-journal-memory logical={}B compressed~={}B reduction={:.1}x combined-reduction={:.1}x",
        journal_len,
        journal_compressed,
        journal_len as f64 / journal_compressed.max(1) as f64,
        memory_2000 as f64 / (memory_0 + journal_compressed).max(1) as f64
    );
    let capture_avg = median_duration(capture_times);
    let resume_avg = median_duration(resume_times);
    let ping_avg = ping_floor;
    let capture_work = capture_avg.saturating_sub(ping_avg).as_secs_f64();
    let resume_work = resume_avg.saturating_sub(ping_avg).as_secs_f64();
    println!(
        "reconnect-time-median capture={:?} exact-resume={:?} speedup={:.1}x incremental-work-speedup={:.1}x",
        capture_avg,
        resume_avg,
        capture_avg.as_secs_f64() / resume_avg.as_secs_f64().max(0.000001),
        capture_work / resume_work.max(0.000001)
    );
    println!(
        "reconnect-logical-bytes capture={}B exact-resume+replay={}B reduction={:.1}x",
        capture_bytes / rounds,
        (resume_bytes + replay_bytes) / rounds,
        (capture_bytes / rounds) as f64 / ((resume_bytes + replay_bytes) / rounds).max(1) as f64
    );
    println!(
        "reconnect-transport-bytes capture={}B exact-resume={}B reduction={:.1}x",
        capture_wire_bytes / rounds,
        resume_wire_bytes / rounds,
        (capture_wire_bytes / rounds) as f64 / (resume_wire_bytes / rounds).max(1) as f64
    );
}

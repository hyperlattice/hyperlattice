use hl_mux::client::MuxClient;
use hl_mux::model::CaptureFormat;
use hl_mux::server::run_server;
use hl_mux::wire::{Request, Response, SpawnRequest};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, Stats};
use std::alloc::System;
use std::hint::black_box;
use std::time::{Duration, Instant};

#[global_allocator]
static GLOBAL_ALLOCATOR: &stats_alloc::StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

fn net_heap_bytes(stats: Stats) -> isize {
    stats.bytes_allocated as isize - stats.bytes_deallocated as isize
}

fn proc_status_kib(key: &str) -> u64 {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return 0;
    };
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix(key)
            && let Some(val) = rest.split_whitespace().next()
            && let Ok(kib) = val.parse::<u64>()
        {
            return kib * 1024;
        }
    }
    0
}

fn fnv1a_128(mut hash: u128, bytes: &[u8]) -> u128 {
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013B;
    for &b in bytes {
        hash ^= u128::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

fn generate_realistic(pane_idx: usize, lines: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(lines * 84);
    for i in 0..lines {
        match i % 10 {
            0 => out.extend_from_slice(
                format!(
                    "\x1b[32m   Compiling\x1b[0m hyperlattice-worker-{pane_idx} v0.1.{:02} (/workspace/crates/mux/src/server.rs:{i})\r\n",
                    i % 97
                )
                .as_bytes(),
            ),
            1 => out.extend_from_slice(
                format!(
                    "2026-12-14T14:23:{:02}.{:03}Z INFO  mux::server pane={pane_idx} req={i} status=ok latency_us={}\r\n",
                    i % 60,
                    (i * 17) % 1000,
                    40 + (i * 13) % 500
                )
                .as_bytes(),
            ),
            2 => out.extend_from_slice(
                format!(
                    "test mux::scrollback::case_{pane_idx}_{i:04} ... \x1b[32mok\x1b[0m ({}ms)\r\n",
                    (i * 7) % 45
                )
                .as_bytes(),
            ),
            3 => out.extend_from_slice(
                format!(
                    "\x1b[33mwarning\x1b[0m: unused variable `buf_{}` in crates/mux/src/render.rs:{} (pane {pane_idx})\r\n",
                    i % 19,
                    100 + (i % 900)
                )
                .as_bytes(),
            ),
            4 => out.extend_from_slice(
                format!(
                    "  --> crates/tui/src/terminal/mod.rs:{}:17 | wrapped long diagnostic message for pane {pane_idx} iteration {i} with extra trailing context\r\n",
                    200 + (i % 800)
                )
                .as_bytes(),
            ),
            5 => out.extend_from_slice(
                format!(
                    "  |   let row_view = screen.scrollback_row_views().nth({i}); // pane={pane_idx}\r\n"
                )
                .as_bytes(),
            ),
            6 => out.extend_from_slice(
                format!(
                    "\x1b[36m[build]\x1b[0m step {i:04}/{lines} cached=true hash={:08x} pane={pane_idx}\r\n",
                    (i.wrapping_mul(2654435761)) & 0xffff_ffff
                )
                .as_bytes(),
            ),
            7 => out.extend_from_slice(
                format!(
                    "GET /api/v1/sessions/sess-{pane_idx}/panes/pane-{} HTTP/1.1 200 OK 4128B\r\n",
                    i % 32
                )
                .as_bytes(),
            ),
            8 => {
                if i % 40 == 8 {
                    out.extend_from_slice(
                        format!("unicode status pane={pane_idx} line={i}: ✓ 日本語 café 🚀\r\n")
                            .as_bytes(),
                    );
                } else {
                    out.extend_from_slice(
                        format!(
                            "worker[{pane_idx}] processed batch={i} items=64 queue_depth={} rss_kib={}\r\n",
                            i % 16,
                            18432 + (i % 512)
                        )
                        .as_bytes(),
                    );
                }
            }
            _ => out.extend_from_slice(
                format!(
                    "    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.{:02}s (pane {pane_idx}, run {i})\r\n",
                    10 + (i % 89)
                )
                .as_bytes(),
            ),
        }
    }
    out.extend_from_slice(format!("===DONE pane={pane_idx}===\r\n").as_bytes());
    out
}

fn generate_stress(pane_idx: usize, lines: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(lines * 82);
    let mut state: u64 =
        0x9e37_79b9_7f4a_7c15 ^ ((pane_idx as u64 + 1).wrapping_mul(0xbf58_476d_1ce4_e5b9));
    let mut next_u64 = || -> u64 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..lines {
        let mut line = [0u8; 78];
        for b in &mut line {
            let r = (next_u64() % 95) as u8;
            *b = 0x20 + r;
        }
        out.extend_from_slice(&line);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("===DONE pane={pane_idx}===\r\n").as_bytes());
    out
}

fn cat_spawn(path: &std::path::Path, scrollback: usize) -> SpawnRequest {
    SpawnRequest {
        argv: vec!["/bin/cat".into(), path.to_string_lossy().into_owned()],
        cwd: None,
        keep_open: true,
        resume: false,
        shell: None,
        shell_none: true,
        interactive: false,
        env: Vec::new(),
        label: None,
        scrollback: Some(scrollback),
        rows: Some(24),
        cols: Some(80),
        stream_output: false,
    }
}

fn idle_spawn() -> SpawnRequest {
    SpawnRequest {
        argv: vec!["/bin/sleep".into(), "60".into()],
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
        stream_output: false,
    }
}

async fn connect(root: &std::path::Path) -> MuxClient {
    for _ in 0..200 {
        if let Ok(client) = MuxClient::connect_root(root, false).await {
            return client;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("mux server did not start");
}

async fn server_memory(client: &MuxClient) -> u64 {
    let Response::ServerStatus(status) = client.request(Request::ServerStatus).await.unwrap()
    else {
        panic!("unexpected response");
    };
    status.memory_bytes.unwrap_or(0)
}

async fn capture_pane(
    client: &MuxClient,
    pane: &hl_mux::model::PaneId,
    session: &str,
    format: CaptureFormat,
    lines: Option<usize>,
) -> Vec<u8> {
    let Response::Capture(capture) = client
        .request(Request::Capture {
            pane: Some(pane.to_string()),
            session: Some(session.into()),
            window: None,
            format,
            trim: true,
            unwrap: false,
            since_revision: None,
            lines,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    capture.decode_bytes().unwrap()
}

fn bench_scroll_render(payload: &[u8], scrollback: usize) -> (Duration, usize) {
    let mut parser = vt100::Parser::new(24, 80, scrollback);
    parser.process(payload);
    let max_scroll = parser.screen().scrollback_rows();
    let started = Instant::now();
    let mut checksum = 0usize;
    // Simulate interactive user scrolling up and down through scrollback
    // reading every visible cell (like render_screen in crates/tui).
    for step in (0..=max_scroll).step_by(4) {
        parser.screen_mut().set_scrollback(step);
        let screen = parser.screen();
        for row in 0..24u16 {
            if let Some(cells) = screen.row_cells(row) {
                for cell in cells {
                    if cell.has_contents() {
                        checksum = checksum.wrapping_add(cell.contents().len());
                    }
                }
            }
        }
    }
    for step in (0..=max_scroll).rev().step_by(4) {
        parser.screen_mut().set_scrollback(step);
        let screen = parser.screen();
        for row in 0..24u16 {
            if let Some(cells) = screen.row_cells(row) {
                for cell in cells {
                    if cell.has_contents() {
                        checksum = checksum.wrapping_add(cell.contents().len());
                    }
                }
            }
        }
    }
    black_box(checksum);
    (started.elapsed(), checksum)
}

#[tokio::main]
async fn main() {
    let mode = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "realistic".into());
    let panes = std::env::args()
        .nth(2)
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(20);
    let scrollback = std::env::args()
        .nth(3)
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(2000);
    let lines = std::env::args()
        .nth(4)
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(2500);

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("mux");
    std::fs::create_dir_all(&root).unwrap();

    let mut payload_paths = Vec::with_capacity(panes);
    let mut sample_payload = Vec::new();
    for i in 0..panes {
        let data = match mode.as_str() {
            "stress" => generate_stress(i, lines),
            _ => generate_realistic(i, lines),
        };
        if i == 0 {
            sample_payload = data.clone();
        }
        let path = temp.path().join(format!("payload_{i}.bin"));
        std::fs::write(&path, &data).unwrap();
        payload_paths.push(path);
    }

    tokio::spawn(run_server(root.clone(), scrollback));
    let client = connect(&root).await;

    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("scrollback-bench".into()),
            window_label: None,
            spawn: idle_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    tokio::time::sleep(Duration::from_millis(150)).await;

    let rss_before = proc_status_kib("VmRSS:");
    let status_rss_before = server_memory(&client).await;
    let heap_region = Region::new(GLOBAL_ALLOCATOR);
    let fill_started = Instant::now();

    let mut pane_ids = Vec::with_capacity(panes);
    for path in &payload_paths {
        let Response::CreatedPane(created_pane) = client
            .request(Request::CreatePane {
                session: Some(session.clone()),
                window: None,
                anchor: None,
                direction: None,
                ratio: 50,
                new_window: true,
                focus: false,
                spawn: cat_spawn(path, scrollback),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        pane_ids.push(created_pane.pane_ids[0].clone());
    }

    // Wait for every pane to finish outputting its sentinel line.
    for (idx, pane) in pane_ids.iter().enumerate() {
        let sentinel = format!("===DONE pane={idx}===");
        loop {
            let tail = capture_pane(&client, pane, &session, CaptureFormat::Text, Some(5)).await;
            if String::from_utf8_lossy(&tail).contains(&sentinel) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    // Brief settle for PTY EOF / child reap.
    tokio::time::sleep(Duration::from_millis(150)).await;
    let fill_elapsed = fill_started.elapsed();

    let rss_after = proc_status_kib("VmRSS:");
    let status_rss_after = server_memory(&client).await;
    let rss_delta = rss_after.saturating_sub(rss_before);
    let heap_delta = net_heap_bytes(heap_region.change());
    let vm_hwm = proc_status_kib("VmHWM:");
    let _ = (status_rss_before, status_rss_after);

    let mut text_hash: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    let mut text_bytes = 0usize;
    let text_started = Instant::now();
    for pane in &pane_ids {
        let bytes = capture_pane(&client, pane, &session, CaptureFormat::Text, None).await;
        text_bytes += bytes.len();
        text_hash = fnv1a_128(text_hash, &bytes);
    }
    let capture_text_elapsed = text_started.elapsed();

    let mut vt_hash: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    let mut vt_bytes = 0usize;
    let vt_started = Instant::now();
    for pane in &pane_ids {
        let bytes = capture_pane(&client, pane, &session, CaptureFormat::Vt, None).await;
        vt_bytes += bytes.len();
        vt_hash = fnv1a_128(vt_hash, &bytes);
    }
    let capture_vt_elapsed = vt_started.elapsed();

    let (scroll_render_elapsed, scroll_checksum) = bench_scroll_render(&sample_payload, scrollback);

    println!(
        "mode={mode} panes={panes} scrollback={scrollback} lines={lines} \
         rss_before={rss_before} rss_after={rss_after} rss_delta={rss_delta} rss_per_pane={} \
         vm_hwm={vm_hwm} heap_delta={heap_delta} heap_per_pane={} \
         fill_ms={:.2} capture_text_ms={:.2} capture_vt_ms={:.2} scroll_render_ms={:.2} \
         text_bytes={text_bytes} text_hash={text_hash:032x} \
         vt_bytes={vt_bytes} vt_hash={vt_hash:032x} scroll_checksum={scroll_checksum}",
        rss_delta / panes as u64,
        heap_delta / panes as isize,
        fill_elapsed.as_secs_f64() * 1000.0,
        capture_text_elapsed.as_secs_f64() * 1000.0,
        capture_vt_elapsed.as_secs_f64() * 1000.0,
        scroll_render_elapsed.as_secs_f64() * 1000.0,
    );
}

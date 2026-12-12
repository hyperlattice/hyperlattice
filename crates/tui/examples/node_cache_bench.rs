use bincode::Options as _;
use hl_mux::model::{NodeInfo, PaneId, SessionId, SessionInfo};
use hyperlattice::hosts::{
    CachedHostSessionReportList as BenchHostSessionReportList,
    CachedNodeReportSource as BenchNodeReportSource, HostSessionsReport, NodePlacementCacheEntry,
    NodeReport, fold_node_cache,
};
use hyperlattice::node_config::{DeclaredNodeCapabilities, NodeAuthMethod, NodeSource};
use hyperlattice::paths::Paths;
use serde::{Serialize, de::DeserializeOwned};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region};
use std::hint::black_box;
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Once};
use std::time::Instant;

#[global_allocator]
static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> = &INSTRUMENTED_SYSTEM;
static PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);
static START_PEAK_SAMPLER: Once = Once::new();

fn current_bytes() -> usize {
    let stats = INSTRUMENTED_SYSTEM.stats();
    stats
        .bytes_allocated
        .saturating_sub(stats.bytes_deallocated)
}

fn start_peak_sampler() {
    START_PEAK_SAMPLER.call_once(|| {
        std::thread::spawn(|| {
            loop {
                PEAK_BYTES.fetch_max(current_bytes(), Ordering::Relaxed);
                std::thread::sleep(std::time::Duration::from_micros(10));
            }
        });
    });
}

fn reset_peak(base: usize) {
    PEAK_BYTES.store(base, Ordering::Relaxed);
}

fn peak_bytes() -> usize {
    PEAK_BYTES.load(Ordering::Relaxed)
}

#[derive(Clone, Copy, Default)]
struct Measurement {
    nanoseconds: f64,
    allocations: f64,
    bytes_allocated: f64,
    peak_bytes: f64,
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_unstable_by(|left, right| left.total_cmp(right));
    values[values.len() / 2]
}

fn measure<T>(iterations: usize, mut operation: impl FnMut() -> T) -> Measurement {
    start_peak_sampler();
    black_box(operation());
    let mut samples = Vec::new();
    for _ in 0..3 {
        let mut total = Measurement::default();
        for _ in 0..iterations {
            let base_current = current_bytes();
            reset_peak(base_current);
            let region = Region::new(GLOBAL);
            let started = Instant::now();
            let output = operation();
            total.nanoseconds += started.elapsed().as_nanos() as f64;
            let stats = region.change();
            total.allocations += stats.allocations as f64;
            total.bytes_allocated += stats.bytes_allocated as f64;
            total.peak_bytes += peak_bytes().saturating_sub(base_current) as f64;
            black_box(output);
        }
        samples.push(Measurement {
            nanoseconds: total.nanoseconds / iterations as f64,
            allocations: total.allocations / iterations as f64,
            bytes_allocated: total.bytes_allocated / iterations as f64,
            peak_bytes: total.peak_bytes / iterations as f64,
        });
    }
    let mut nanoseconds = samples
        .iter()
        .map(|sample| sample.nanoseconds)
        .collect::<Vec<_>>();
    let mut allocations = samples
        .iter()
        .map(|sample| sample.allocations)
        .collect::<Vec<_>>();
    let mut bytes_allocated = samples
        .iter()
        .map(|sample| sample.bytes_allocated)
        .collect::<Vec<_>>();
    let mut peak_bytes = samples
        .iter()
        .map(|sample| sample.peak_bytes)
        .collect::<Vec<_>>();
    Measurement {
        nanoseconds: median(&mut nanoseconds),
        allocations: median(&mut allocations),
        bytes_allocated: median(&mut bytes_allocated),
        peak_bytes: median(&mut peak_bytes),
    }
}

fn encode_compressed<T: Serialize + ?Sized>(value: &T) -> Vec<u8> {
    let encoded = bincode::options()
        .with_varint_encoding()
        .serialize(value)
        .unwrap();
    lz4_flex::block::compress_prepend_size(&encoded)
}

fn decode_compressed<T: DeserializeOwned>(bytes: &[u8]) -> T {
    let encoded = lz4_flex::block::decompress_size_prepended(bytes).unwrap();
    bincode::options()
        .with_varint_encoding()
        .deserialize(&encoded)
        .unwrap()
}

fn encode_frame<T: Serialize + ?Sized>(value: &T) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = lz4_flex::frame::FrameEncoder::new(&mut bytes);
        bincode::options()
            .with_varint_encoding()
            .serialize_into(&mut encoder, value)
            .unwrap();
        encoder.finish().unwrap();
    }
    bytes
}

fn decode_frame<T: DeserializeOwned>(bytes: &[u8]) -> T {
    bincode::options()
        .with_varint_encoding()
        .deserialize_from(lz4_flex::frame::FrameDecoder::new(bytes))
        .unwrap()
}

fn encode_bincode<T: Serialize + ?Sized>(value: &T) -> Vec<u8> {
    bincode::options()
        .with_varint_encoding()
        .serialize(value)
        .unwrap()
}

fn decode_bincode<T: DeserializeOwned>(bytes: &[u8]) -> T {
    bincode::options()
        .with_varint_encoding()
        .deserialize(bytes)
        .unwrap()
}

fn node_report(index: usize) -> NodeReport {
    let online = !index.is_multiple_of(7);
    let tags = match index % 5 {
        0 => vec!["linux".into(), "gpu".into(), "compute".into()],
        1 => vec!["linux".into()],
        2 => vec!["darwin".into(), "laptop".into()],
        _ => Vec::new(),
    };
    NodeReport {
        name: format!("mesh-node-{index:05}"),
        aliases: if index.is_multiple_of(11) {
            vec![format!("mesh-alias-{index:05}")]
        } else {
            Vec::new()
        },
        endpoint: format!("tcp://100.64.{}.{}:7411", (index / 256) % 256, index % 256).into(),
        source: match index % 4 {
            0 => NodeSource::Static,
            1 => NodeSource::Registry,
            _ => NodeSource::Discovered,
        },
        auth_method: match index % 3 {
            0 => NodeAuthMethod::Token,
            1 => NodeAuthMethod::Ssh,
            _ => NodeAuthMethod::Tailscale,
        },
        declared: Some(DeclaredNodeCapabilities {
            tags: tags.clone(),
            os: Some(
                if index.is_multiple_of(2) {
                    "linux"
                } else {
                    "macos"
                }
                .into(),
            ),
            arch: Some(
                if index.is_multiple_of(3) {
                    "aarch64"
                } else {
                    "x86_64"
                }
                .into(),
            ),
            repositories: vec![format!("repo-{}", index % 17)],
            providers: vec!["codex".into()],
            max_concurrency: Some(4 + (index % 5)),
        }),
        speculative: index % 4 >= 2,
        online,
        node: online.then(|| {
            Arc::new(NodeInfo {
                id: format!("node:{index:032x}").parse().unwrap(),
                name: format!("mesh-node-{index:05}"),
                os: if index.is_multiple_of(2) {
                    "linux".into()
                } else {
                    "macos".into()
                },
                arch: if index.is_multiple_of(3) {
                    "aarch64".into()
                } else {
                    "x86_64".into()
                },
                tags,
            })
        }),
        sessions: online.then_some(index % 9),
        panes: online.then_some((index % 9) * 2 + 1),
        active_panes: online.then_some(index % 9 + 1),
        memory_bytes: online.then(|| 128 * 1024 * 1024 + index as u64 * 65_537),
        rtt_ms: online.then(|| 0.25 + (index % 200) as f64 / 10.0),
        error: (!online).then(|| "timed out after 1.0s".into()),
        cached: false,
        probed_at: Some(chrono::Utc::now()),
    }
}

fn host_session_report(index: usize) -> HostSessionsReport {
    let node = node_report(index);
    let sessions = (0..(1 + index % 8))
        .map(|session| SessionInfo {
            id: SessionId::from_str(&format!("session:{index:05}-{session:03}")).unwrap(),
            label: Some(format!(
                "worker-{session}-project-{}",
                (index + session) % 23
            )),
            windows: 1 + (session % 3),
            panes: 1 + ((index + session) % 6),
            pane_ids: (0..(1 + ((index + session) % 6)))
                .map(|pane| {
                    PaneId::from_str(&format!("pane:{index:05}-{session:03}-{pane:02}")).unwrap()
                })
                .collect(),
        })
        .collect::<Vec<_>>();
    HostSessionsReport {
        name: node.name,
        aliases: node.aliases,
        endpoint: node.endpoint.to_string(),
        source: node.source,
        auth_method: node.auth_method,
        declared: node.declared,
        speculative: node.speculative,
        online: node.online,
        node: node.node.as_deref().cloned(),
        active_panes: node.active_panes,
        memory_bytes: node.memory_bytes,
        sessions,
        session_revision: index as u64 * 31,
        rtt_ms: node.rtt_ms,
        error: node.error,
        cached: false,
        probed_at: node.probed_at,
    }
}

fn materialized_node_report(report: &HostSessionsReport) -> NodeReport {
    NodeReport {
        name: report.name.clone(),
        aliases: report.aliases.clone(),
        endpoint: report.endpoint.clone().into(),
        source: report.source,
        auth_method: report.auth_method,
        declared: report.declared.clone(),
        speculative: report.speculative,
        online: report.online,
        node: report.node.clone().map(Arc::new),
        sessions: report.online.then_some(report.sessions.len()),
        panes: report.online.then(|| {
            report
                .sessions
                .iter()
                .map(|session| session.panes)
                .sum::<usize>()
        }),
        active_panes: report.active_panes,
        memory_bytes: report.memory_bytes,
        rtt_ms: report.rtt_ms,
        error: report.error.clone(),
        cached: false,
        probed_at: report.probed_at,
    }
}

fn projection_row(label: &str, reports: &[HostSessionsReport], iterations: usize) {
    let streaming = encode_frame(&BenchNodeReportSource::HostSessions(reports));
    let materialized = measure(iterations, || {
        let nodes = reports
            .iter()
            .map(materialized_node_report)
            .collect::<Vec<_>>();
        encode_frame(&BenchNodeReportSource::Nodes(&nodes))
    });
    let streamed = measure(iterations, || {
        encode_frame(&BenchNodeReportSource::HostSessions(reports))
    });
    assert_eq!(
        streaming,
        encode_frame(&BenchNodeReportSource::Nodes(
            &reports
                .iter()
                .map(materialized_node_report)
                .collect::<Vec<_>>()
        ))
    );
    println!(
        "{label}: materialized-projection={:.1}us/{:.0}alloc/{:.1}KiB streaming-projection={:.1}us/{:.0}alloc/{:.1}KiB ({:.2}x faster, {:.2}x less allocation traffic)",
        materialized.nanoseconds / 1_000.0,
        materialized.allocations,
        materialized.bytes_allocated / 1024.0,
        streamed.nanoseconds / 1_000.0,
        streamed.allocations,
        streamed.bytes_allocated / 1024.0,
        materialized.nanoseconds / streamed.nanoseconds,
        materialized.bytes_allocated / streamed.bytes_allocated,
    );
}

fn scan_report_load(acc: &mut usize, report: &NodeReport) {
    if report.online && report.node.is_some() {
        *acc += report.active_panes.or(report.panes).unwrap_or(0);
    }
}

fn materializing_cache_file_scan(path: &std::path::Path) -> usize {
    let bytes = std::fs::read(path).unwrap();
    let reports = decode_frame::<Vec<NodeReport>>(bytes.strip_prefix(b"HLNC1").unwrap());
    let mut acc = 0;
    for report in &reports {
        scan_report_load(&mut acc, report);
    }
    black_box(reports);
    acc
}

fn streaming_cache_file_scan(paths: &Paths) -> usize {
    fold_node_cache(paths, 0usize, |acc, report: NodePlacementCacheEntry| {
        if report.online && report.node.is_some() {
            *acc += report.active_panes.or(report.panes).unwrap_or(0);
        }
    })
    .unwrap()
}

fn node_cache_bytes(nodes: &[NodeReport]) -> Vec<u8> {
    let mut bytes = b"HLNC1".to_vec();
    bytes.extend(encode_frame(&BenchNodeReportSource::Nodes(nodes)));
    bytes
}

fn cache_scan_row(label: &str, bytes: &[u8], iterations: usize) {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths {
        config: temp.path().join("config"),
        data: temp.path().join("data"),
    };
    std::fs::create_dir_all(&paths.data).unwrap();
    let cache_file = paths.data.join("node-cache.bin");
    std::fs::write(&cache_file, bytes).unwrap();
    assert_eq!(
        materializing_cache_file_scan(&cache_file),
        streaming_cache_file_scan(&paths)
    );
    let materialized = measure(iterations, || materializing_cache_file_scan(&cache_file));
    let streamed = measure(iterations, || streaming_cache_file_scan(&paths));
    println!(
        "{label}: materializing-scan={:.1}us/{:.0}alloc/{:.1}KiB-gross/{:.1}KiB-peak streaming-scan={:.1}us/{:.0}alloc/{:.1}KiB-gross/{:.1}KiB-peak ({:.2}x faster, {:.1}x less peak memory)",
        materialized.nanoseconds / 1_000.0,
        materialized.allocations,
        materialized.bytes_allocated / 1024.0,
        materialized.peak_bytes / 1024.0,
        streamed.nanoseconds / 1_000.0,
        streamed.allocations,
        streamed.bytes_allocated / 1024.0,
        streamed.peak_bytes / 1024.0,
        materialized.nanoseconds / streamed.nanoseconds,
        materialized.peak_bytes / streamed.peak_bytes.max(1.0),
    );
}

fn report_rows<'a, J, B>(
    label: &str,
    json_values: &'a [J],
    iterations: usize,
    wrap: impl Fn(&'a [J]) -> B,
) where
    J: Serialize + DeserializeOwned,
    B: Serialize,
{
    let binary_values = wrap(json_values);
    let json = serde_json::to_vec(json_values).unwrap();
    let raw_bincode = encode_bincode(&binary_values);
    let compressed = encode_compressed(&binary_values);
    let json_encode = measure(iterations, || serde_json::to_vec(json_values).unwrap());
    let json_decode = measure(iterations, || {
        serde_json::from_slice::<Vec<J>>(&json).unwrap()
    });
    let bincode_encode = measure(iterations, || encode_bincode(&wrap(json_values)));
    let bincode_decode = measure(iterations, || decode_bincode::<Vec<J>>(&raw_bincode));
    let compressed_encode = measure(iterations, || encode_compressed(&wrap(json_values)));
    let compressed_decode = measure(iterations, || decode_compressed::<Vec<J>>(&compressed));
    let frame = encode_frame(&binary_values);
    let frame_encode = measure(iterations, || encode_frame(&wrap(json_values)));
    let frame_decode = measure(iterations, || decode_frame::<Vec<J>>(&frame));
    println!(
        "{label}: json={}B bincode={}B lz4-block={}B lz4-frame={}B ({:.1}x smaller than json)",
        json.len(),
        raw_bincode.len(),
        compressed.len(),
        frame.len(),
        json.len() as f64 / frame.len() as f64
    );
    println!(
        "  encode json={:.1}us/{:.0}alloc/{:.1}KiB bincode={:.1}us/{:.0}alloc/{:.1}KiB lz4-block={:.1}us/{:.0}alloc/{:.1}KiB lz4-frame={:.1}us/{:.0}alloc/{:.1}KiB",
        json_encode.nanoseconds / 1_000.0,
        json_encode.allocations,
        json_encode.bytes_allocated / 1024.0,
        bincode_encode.nanoseconds / 1_000.0,
        bincode_encode.allocations,
        bincode_encode.bytes_allocated / 1024.0,
        compressed_encode.nanoseconds / 1_000.0,
        compressed_encode.allocations,
        compressed_encode.bytes_allocated / 1024.0,
        frame_encode.nanoseconds / 1_000.0,
        frame_encode.allocations,
        frame_encode.bytes_allocated / 1024.0,
    );
    println!(
        "  decode json={:.1}us/{:.0}alloc/{:.1}KiB bincode={:.1}us/{:.0}alloc/{:.1}KiB lz4-block={:.1}us/{:.0}alloc/{:.1}KiB lz4-frame={:.1}us/{:.0}alloc/{:.1}KiB",
        json_decode.nanoseconds / 1_000.0,
        json_decode.allocations,
        json_decode.bytes_allocated / 1024.0,
        bincode_decode.nanoseconds / 1_000.0,
        bincode_decode.allocations,
        bincode_decode.bytes_allocated / 1024.0,
        compressed_decode.nanoseconds / 1_000.0,
        compressed_decode.allocations,
        compressed_decode.bytes_allocated / 1024.0,
        frame_decode.nanoseconds / 1_000.0,
        frame_decode.allocations,
        frame_decode.bytes_allocated / 1024.0,
    );
}

fn main() {
    for count in [100usize, 1_000, 5_000] {
        let nodes = (0..count).map(node_report).collect::<Vec<_>>();
        report_rows(
            &format!("node-reports[{count}]"),
            &nodes,
            30,
            BenchNodeReportSource::Nodes,
        );
        cache_scan_row(
            &format!("node-cache-file-scan[{count}]"),
            &node_cache_bytes(&nodes),
            30,
        );
        let sessions = (0..count).map(host_session_report).collect::<Vec<_>>();
        report_rows(
            &format!("host-session-reports[{count}]"),
            &sessions,
            20,
            BenchHostSessionReportList::from,
        );
        projection_row(&format!("host-to-node-projection[{count}]"), &sessions, 20);
    }
    let count = 25_000usize;
    let nodes = (0..count).map(node_report).collect::<Vec<_>>();
    cache_scan_row(
        &format!("node-cache-file-scan[{count}]"),
        &node_cache_bytes(&nodes),
        20,
    );
}

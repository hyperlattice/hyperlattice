use hl_core::{NodeCapabilities, NodeId, NodeName, NodeRecord, NodeSource};
use hyperlattice::nodes::{merge_nodes, parse_tailscale_status};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region};
use std::fmt::Write as _;
use std::hint::black_box;
use std::time::Instant;

#[global_allocator]
static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> = &INSTRUMENTED_SYSTEM;

fn tailscale_fixture(peers: usize) -> Vec<u8> {
    let mut out = String::with_capacity(peers * 900);
    out.push_str(
        r#"{"BackendState":"Running","Self":{"ID":"n-self","StableID":"stable-self","PublicKey":"nodekey:self","HostName":"laptop","DNSName":"laptop.tail1234.ts.net.","OS":"linux","TailscaleIPs":["100.64.0.1"],"Tags":["tag:hyperlattice"],"Online":true},"Peer":{"#,
    );
    for index in 0..peers {
        if index != 0 {
            out.push(',');
        }
        let host = format!("worker-{index:05}");
        write!(
            out,
            r#""nodekey:{index:05}":{{"ID":"n{index}","StableID":"stable-{index}","PublicKey":"nodekey:{index:05}","HostName":"{host}","DNSName":"{host}.tail1234.ts.net.","OS":"{}","UserID":{},"TailscaleIPs":["100.64.{}.{}","fd7a:115c:a1e0::{index:x}"],"Tags":["tag:hyperlattice","tag:{}"],"Addrs":["192.0.2.{}:{}"],"CurAddr":"192.0.2.{}:{}","Relay":"sfo","RxBytes":{},"TxBytes":{},"Created":"2026-01-01T00:00:00Z","LastWrite":"2026-12-01T00:00:00Z","LastSeen":"2026-12-12T00:00:00Z","LastHandshake":"2026-12-12T00:00:00Z","Online":{},"ExitNode":false,"ExitNodeOption":false,"Active":true,"PeerAPIURL":["http://100.64.{}.{}:51115"],"Capabilities":["https","funnel"],"CapMap":{{"https":[]}},"InNetworkMap":true,"InMagicSock":true,"InEngine":true}}"#,
            if index % 7 == 0 { "macos" } else { "linux" },
            1000 + index,
            1 + (index % 200),
            1 + (index % 250),
            if index % 11 == 0 { "gpu" } else { "linux" },
            1 + (index % 200),
            41641 + (index % 1000),
            1 + (index % 200),
            41641 + (index % 1000),
            index * 977,
            index * 443,
            index % 3 != 0,
            1 + (index % 200),
            1 + (index % 250),
        )
        .unwrap();
    }
    out.push_str("}}");
    out.into_bytes()
}

fn parse_timed(bytes: &[u8], iterations: usize) -> (f64, usize, usize, usize) {
    let mut elapsed = 0_u128;
    let mut allocated = 0_usize;
    let mut nodes_len = 0_usize;
    let mut cache_bytes = 0_usize;
    for _ in 0..iterations {
        let start = Instant::now();
        let (nodes, allocation) = {
            let region = Region::new(GLOBAL);
            let nodes = parse_tailscale_status(black_box(bytes), None).unwrap();
            (nodes, region.change().bytes_allocated)
        };
        elapsed += start.elapsed().as_nanos();
        allocated += allocation;
        nodes_len = nodes.len();
        cache_bytes = serde_json::to_vec(&nodes).unwrap().len();
        black_box(nodes);
    }
    (
        elapsed as f64 / iterations as f64,
        allocated / iterations,
        nodes_len,
        cache_bytes,
    )
}

fn value_parse_timed(bytes: &[u8], iterations: usize) -> (f64, usize) {
    let mut elapsed = 0_u128;
    let mut allocated = 0_usize;
    for _ in 0..iterations {
        let start = Instant::now();
        let allocation = {
            let region = Region::new(GLOBAL);
            let value: serde_json::Value = serde_json::from_slice(black_box(bytes)).unwrap();
            black_box(&value);
            region.change().bytes_allocated
        };
        elapsed += start.elapsed().as_nanos();
        allocated += allocation;
    }
    (elapsed as f64 / iterations as f64, allocated / iterations)
}

fn static_record(index: usize) -> NodeRecord {
    let mut node = NodeRecord::new(
        NodeId::new(format!("static:worker-{index:05}")),
        NodeName::new(format!("worker-{index:05}")),
        NodeSource::Static,
    );
    node.endpoint = Some(format!("ssh://worker-{index:05}/127.0.0.1:7411"));
    node.capabilities = NodeCapabilities {
        os: Some("linux".into()),
        arch: Some("x86_64".into()),
        tags: vec!["heavy".into()],
        repos: vec!["hyperlattice".into()],
    };
    node
}

fn merge_timed(static_nodes: &[NodeRecord], discovered: &[NodeRecord]) -> (f64, usize, usize) {
    let start = Instant::now();
    let (merged, allocation) = {
        let region = Region::new(GLOBAL);
        let merged = merge_nodes(black_box(static_nodes), black_box(discovered));
        (merged, region.change().bytes_allocated)
    };
    (start.elapsed().as_nanos() as f64, allocation, merged.len())
}

fn main() {
    for peers in [25_usize, 250, 1_000] {
        let fixture = tailscale_fixture(peers);
        let iterations = if peers <= 250 { 100 } else { 20 };
        let (typed_ns, typed_allocated, nodes, cache_bytes) = parse_timed(&fixture, iterations);
        let (value_ns, value_allocated) = value_parse_timed(&fixture, iterations);
        println!(
            "parse peers={peers} raw_bytes={} typed_ns={typed_ns:.0} value_ns={value_ns:.0} parse_speedup={:.2}x typed_allocated_bytes={typed_allocated} value_allocated_bytes={value_allocated} allocation_reduction={:.2}x nodes={nodes} compact_cache_bytes={cache_bytes} cache_size_reduction={:.2}x",
            fixture.len(),
            value_ns / typed_ns,
            value_allocated as f64 / typed_allocated.max(1) as f64,
            fixture.len() as f64 / cache_bytes.max(1) as f64,
        );
    }

    for count in [100_usize, 500, 1_000] {
        let static_nodes: Vec<_> = (0..count).map(static_record).collect();
        let fixture = tailscale_fixture(count);
        let discovered = parse_tailscale_status(&fixture, None)
            .unwrap()
            .into_iter()
            .filter(|node| !node.local)
            .collect::<Vec<_>>();
        let (merge_ns, merge_allocated, merged) = merge_timed(&static_nodes, &discovered);
        println!(
            "merge nodes={count} merge_ns={merge_ns:.0} merge_allocated_bytes={merge_allocated} merged={merged}"
        );
    }
}

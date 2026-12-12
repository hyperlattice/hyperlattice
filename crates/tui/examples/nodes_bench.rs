use hyperlattice::hosts::{TailscalePeer, parse_tailscale_status};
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

fn parse_timed(bytes: &[u8], iterations: usize) -> (f64, usize, usize, usize, usize, usize) {
    let mut elapsed = 0_u128;
    let mut allocations = 0_usize;
    let mut allocated = 0_usize;
    let mut live = 0_usize;
    let mut peers_len = 0_usize;
    let mut compact_bytes = 0_usize;
    for _ in 0..iterations {
        let start = Instant::now();
        let (peers, allocation, live_bytes, allocation_count) = {
            let region = Region::new(GLOBAL);
            let peers = parse_tailscale_status(black_box(bytes)).unwrap();
            let stats = region.change();
            (
                peers,
                stats.bytes_allocated,
                stats
                    .bytes_allocated
                    .saturating_sub(stats.bytes_deallocated),
                stats.allocations,
            )
        };
        elapsed += start.elapsed().as_nanos();
        allocated += allocation;
        live += live_bytes;
        allocations += allocation_count;
        peers_len = peers.len();
        compact_bytes = bincode::serialize(&peers).unwrap().len();
        black_box(peers);
    }
    (
        elapsed as f64 / iterations as f64,
        allocated / iterations,
        live / iterations,
        allocations / iterations,
        peers_len,
        compact_bytes,
    )
}

fn cache_decode_timed(bytes: &[u8], iterations: usize) -> (f64, usize, usize, usize) {
    let mut elapsed = 0_u128;
    let mut allocated = 0_usize;
    let mut live = 0_usize;
    let mut allocations = 0_usize;
    for _ in 0..iterations {
        let start = Instant::now();
        let stats = {
            let region = Region::new(GLOBAL);
            let peers: Vec<TailscalePeer> = bincode::deserialize(black_box(bytes)).unwrap();
            black_box(&peers);
            region.change()
        };
        elapsed += start.elapsed().as_nanos();
        allocated += stats.bytes_allocated;
        live += stats
            .bytes_allocated
            .saturating_sub(stats.bytes_deallocated);
        allocations += stats.allocations;
    }
    (
        elapsed as f64 / iterations as f64,
        allocated / iterations,
        live / iterations,
        allocations / iterations,
    )
}

fn value_parse_timed(bytes: &[u8], iterations: usize) -> (f64, usize, usize) {
    let mut elapsed = 0_u128;
    let mut allocated = 0_usize;
    let mut live = 0_usize;
    for _ in 0..iterations {
        let start = Instant::now();
        let stats = {
            let region = Region::new(GLOBAL);
            let value: serde_json::Value = serde_json::from_slice(black_box(bytes)).unwrap();
            black_box(&value);
            region.change()
        };
        elapsed += start.elapsed().as_nanos();
        allocated += stats.bytes_allocated;
        live += stats
            .bytes_allocated
            .saturating_sub(stats.bytes_deallocated);
    }
    (
        elapsed as f64 / iterations as f64,
        allocated / iterations,
        live / iterations,
    )
}

fn main() {
    for peers in [25_usize, 250, 1_000, 5_000] {
        let fixture = tailscale_fixture(peers);
        let iterations = match peers {
            0..=250 => 100,
            1_000 => 20,
            _ => 5,
        };
        let (parse_ns, parse_allocated, parse_live, parse_allocations, parsed, compact_bytes) =
            parse_timed(&fixture, iterations);
        let (value_ns, value_allocated, value_live) = value_parse_timed(&fixture, iterations);
        let cache = bincode::serialize(&parse_tailscale_status(&fixture).unwrap()).unwrap();
        let (cache_decode_ns, cache_allocated, cache_live, cache_allocations) =
            cache_decode_timed(&cache, iterations);
        println!(
            "parse peers={peers} raw_bytes={} parse_ns={parse_ns:.0} value_ns={value_ns:.0} parse_speedup={:.2}x parse_allocated_bytes={parse_allocated} parse_live_bytes={parse_live} parse_allocations={parse_allocations} value_allocated_bytes={value_allocated} value_live_bytes={value_live} allocation_reduction={:.2}x live_memory_reduction={:.2}x parsed={parsed} compact_cache_bytes={compact_bytes} cache_decode_ns={cache_decode_ns:.0} cache_speedup={:.2}x cache_allocated_bytes={cache_allocated} cache_live_bytes={cache_live} cache_allocations={cache_allocations} cache_size_reduction={:.2}x",
            fixture.len(),
            value_ns / parse_ns,
            value_allocated as f64 / parse_allocated.max(1) as f64,
            value_live as f64 / parse_live.max(1) as f64,
            parse_ns / cache_decode_ns.max(1.0),
            fixture.len() as f64 / compact_bytes.max(1) as f64,
        );
    }
}

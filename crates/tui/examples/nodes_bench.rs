use bincode::Options as _;
use hyperlattice::hosts::{TailscalePeer, parse_tailscale_status};
use serde::Deserialize;
use serde::de::{IgnoredAny, MapAccess, SeqAccess, Visitor};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region};
use std::borrow::Cow;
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

#[allow(dead_code)]
#[derive(Debug)]
struct BaselineTailscalePeer {
    name: String,
    registry_name: String,
    dns_name: Option<String>,
    os: Option<String>,
    online: bool,
    ips: Vec<String>,
    tags: Vec<String>,
    suggested_endpoint: Option<String>,
}

fn baseline_registry_name(raw: &str) -> String {
    let mut output = String::with_capacity(raw.len().min(64));
    let mut last_dash = false;
    for byte in raw.bytes().map(|byte| byte.to_ascii_lowercase()) {
        let valid = byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-');
        let byte = if valid { byte } else { b'-' };
        if byte == b'-' {
            if output.is_empty() || last_dash {
                continue;
            }
            last_dash = true;
        } else {
            last_dash = false;
        }
        if output.len() < 64 {
            output.push(byte as char);
        }
    }
    while output.ends_with('-') {
        output.pop();
    }
    if output.is_empty() {
        "tailscale-peer".into()
    } else {
        output
    }
}

#[derive(Debug, Default)]
struct BaselineStatusDocument<'a> {
    peers: Vec<BaselinePeerDocument<'a>>,
}

impl<'de> Deserialize<'de> for BaselineStatusDocument<'de> {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct StatusVisitor;

        impl<'de> Visitor<'de> for StatusVisitor {
            type Value = BaselineStatusDocument<'de>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a Tailscale status object")
            }

            fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut peers = Vec::new();
                while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                    if key.as_ref() == "Peer" {
                        peers = map.next_value::<BaselinePeerEntries<'de>>()?.0;
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(BaselineStatusDocument { peers })
            }
        }

        deserializer.deserialize_map(StatusVisitor)
    }
}

struct BaselinePeerEntries<'a>(Vec<BaselinePeerDocument<'a>>);

impl<'de> Deserialize<'de> for BaselinePeerEntries<'de> {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct PeerEntriesVisitor;

        impl<'de> Visitor<'de> for PeerEntriesVisitor {
            type Value = BaselinePeerEntries<'de>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a Tailscale peer map")
            }

            fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut entries = Vec::new();
                while map.next_key::<IgnoredAny>()?.is_some() {
                    entries.push(map.next_value::<BaselinePeerDocument<'de>>()?);
                }
                Ok(BaselinePeerEntries(entries))
            }
        }

        deserializer.deserialize_map(PeerEntriesVisitor)
    }
}

#[derive(Debug)]
struct BaselineStringList(Vec<String>);

impl<'de> Deserialize<'de> for BaselineStringList {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct StringListVisitor;

        impl<'de> Visitor<'de> for StringListVisitor {
            type Value = BaselineStringList;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a string array")
            }

            fn visit_seq<A>(self, mut seq: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut values = Vec::new();
                while let Some(value) = seq.next_element::<Cow<'de, str>>()? {
                    values.push(value.into_owned());
                }
                Ok(BaselineStringList(values))
            }
        }

        deserializer.deserialize_seq(StringListVisitor)
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct BaselinePeerDocument<'a> {
    #[serde(rename = "HostName", borrow)]
    host_name: Option<Cow<'a, str>>,
    #[serde(rename = "DNSName", borrow)]
    dns_name: Option<Cow<'a, str>>,
    #[serde(rename = "OS", borrow)]
    os: Option<Cow<'a, str>>,
    #[serde(rename = "Online")]
    online: Option<bool>,
    #[serde(rename = "TailscaleIPs")]
    ips: Option<BaselineStringList>,
    #[serde(rename = "Tags")]
    tags: Option<BaselineStringList>,
}

fn baseline_nonempty(value: Option<Cow<'_, str>>) -> Option<String> {
    value.and_then(|value| {
        if value.as_ref().is_empty() {
            None
        } else {
            Some(value.into_owned())
        }
    })
}

fn baseline_dns_name(value: Option<Cow<'_, str>>) -> Option<String> {
    value.and_then(|value| {
        let trimmed = value.as_ref().trim_end_matches('.');
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

fn parse_baseline_tailscale_status(bytes: &[u8]) -> Vec<BaselineTailscalePeer> {
    let status: BaselineStatusDocument<'_> = sonic_rs::from_slice(bytes).unwrap();
    let mut peers = Vec::with_capacity(status.peers.len());
    for peer in status.peers {
        let dns_name = baseline_dns_name(peer.dns_name);
        let host_name = baseline_nonempty(peer.host_name);
        let name = host_name
            .as_deref()
            .or(dns_name.as_deref())
            .unwrap_or("tailscale-peer")
            .to_owned();
        let ips: Vec<String> = peer.ips.map(|ips| ips.0).unwrap_or_default();
        let suggested_endpoint = ips
            .iter()
            .find(|ip| ip.parse::<std::net::Ipv4Addr>().is_ok())
            .or(ips.first())
            .map(|ip| format!("tcp://{ip}:7411"));
        peers.push(BaselineTailscalePeer {
            registry_name: baseline_registry_name(&name),
            name,
            dns_name,
            os: baseline_nonempty(peer.os),
            online: peer.online.unwrap_or(false),
            ips,
            tags: peer.tags.map(|tags| tags.0).unwrap_or_default(),
            suggested_endpoint,
        });
    }
    peers.sort_by(|left, right| left.registry_name.cmp(&right.registry_name));
    peers
}

fn median_nanos(mut samples: Vec<u128>) -> f64 {
    samples.sort_unstable();
    samples[samples.len() / 2] as f64
}

fn parse_timed(bytes: &[u8], iterations: usize) -> (f64, usize, usize, usize, usize, usize) {
    let mut samples = Vec::with_capacity(iterations);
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
        samples.push(start.elapsed().as_nanos());
        allocated += allocation;
        live += live_bytes;
        allocations += allocation_count;
        peers_len = peers.len();
        let encoded = bincode::options()
            .with_varint_encoding()
            .serialize(&peers)
            .unwrap();
        compact_bytes = 5 + lz4_flex::block::compress_prepend_size(&encoded).len();
        black_box(peers);
    }
    (
        median_nanos(samples),
        allocated / iterations,
        live / iterations,
        allocations / iterations,
        peers_len,
        compact_bytes,
    )
}

fn cache_decode_timed(bytes: &[u8], iterations: usize) -> (f64, usize, usize, usize) {
    let mut samples = Vec::with_capacity(iterations);
    let mut allocated = 0_usize;
    let mut live = 0_usize;
    let mut allocations = 0_usize;
    for _ in 0..iterations {
        let start = Instant::now();
        let stats = {
            let region = Region::new(GLOBAL);
            let peers: Vec<TailscalePeer> = {
                let encoded =
                    lz4_flex::block::decompress_size_prepended(black_box(&bytes[5..])).unwrap();
                bincode::options()
                    .with_varint_encoding()
                    .deserialize(black_box(&encoded))
                    .unwrap()
            };
            black_box(&peers);
            region.change()
        };
        samples.push(start.elapsed().as_nanos());
        allocated += stats.bytes_allocated;
        live += stats
            .bytes_allocated
            .saturating_sub(stats.bytes_deallocated);
        allocations += stats.allocations;
    }
    (
        median_nanos(samples),
        allocated / iterations,
        live / iterations,
        allocations / iterations,
    )
}

fn baseline_parse_timed(bytes: &[u8], iterations: usize) -> (f64, usize, usize, usize) {
    let mut samples = Vec::with_capacity(iterations);
    let mut allocated = 0_usize;
    let mut live = 0_usize;
    let mut allocations = 0_usize;
    for _ in 0..iterations {
        let start = Instant::now();
        let stats = {
            let region = Region::new(GLOBAL);
            let peers = parse_baseline_tailscale_status(black_box(bytes));
            black_box(&peers);
            region.change()
        };
        samples.push(start.elapsed().as_nanos());
        allocated += stats.bytes_allocated;
        live += stats
            .bytes_allocated
            .saturating_sub(stats.bytes_deallocated);
        allocations += stats.allocations;
    }
    (
        median_nanos(samples),
        allocated / iterations,
        live / iterations,
        allocations / iterations,
    )
}

fn main() {
    for peers in [25_usize, 250, 1_000, 5_000] {
        let fixture = tailscale_fixture(peers);
        let iterations = std::env::var("BENCH_ITERATIONS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(match peers {
                0..=250 => 100,
                1_000 => 20,
                _ => 5,
            });
        let (parse_ns, parse_allocated, parse_live, parse_allocations, parsed, compact_bytes) =
            parse_timed(&fixture, iterations);
        let (baseline_ns, baseline_allocated, baseline_live, baseline_allocations) =
            baseline_parse_timed(&fixture, iterations);
        let encoded = bincode::options()
            .with_varint_encoding()
            .serialize(&parse_tailscale_status(&fixture).unwrap())
            .unwrap();
        let mut cache = b"HLTS1".to_vec();
        cache.extend_from_slice(&lz4_flex::block::compress_prepend_size(&encoded));
        let (cache_decode_ns, cache_allocated, cache_live, cache_allocations) =
            cache_decode_timed(&cache, iterations);
        println!(
            "parse peers={peers} raw_bytes={} parse_ns={parse_ns:.0} baseline_ns={baseline_ns:.0} parse_speedup={:.2}x parse_allocated_bytes={parse_allocated} parse_live_bytes={parse_live} parse_allocations={parse_allocations} baseline_allocated_bytes={baseline_allocated} baseline_live_bytes={baseline_live} baseline_allocations={baseline_allocations} allocation_reduction={:.2}x live_memory_reduction={:.2}x allocation_count_reduction={:.2}x parsed={parsed} compact_cache_bytes={compact_bytes} cache_decode_ns={cache_decode_ns:.0} cache_speedup={:.2}x cache_allocated_bytes={cache_allocated} cache_live_bytes={cache_live} cache_allocations={cache_allocations} cache_size_reduction={:.2}x",
            fixture.len(),
            baseline_ns / parse_ns,
            baseline_allocated as f64 / parse_allocated.max(1) as f64,
            baseline_live as f64 / parse_live.max(1) as f64,
            baseline_allocations as f64 / parse_allocations.max(1) as f64,
            parse_ns / cache_decode_ns.max(1.0),
            fixture.len() as f64 / compact_bytes.max(1) as f64,
        );
    }
}

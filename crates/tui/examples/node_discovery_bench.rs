use hyperlattice::hosts::{
    TailscalePeer, decode_tailscale_discovery_cache, decode_tailscale_discovery_cache_owned,
    encode_tailscale_discovery_cache, parse_tailscale_discovery, parse_tailscale_status,
    tailscale_status_peers,
};
use hyperlattice::node_config::DiscoveryConfig;
use hyperlattice::paths::Paths;
use serde::Deserialize;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region};
use std::borrow::Cow;
use std::hint::black_box;
use std::time::Instant;

#[global_allocator]
static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> = &INSTRUMENTED_SYSTEM;

fn registry_name(raw: &str) -> String {
    let mut output = String::new();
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

fn parse_tailscale_status_value(bytes: &[u8]) -> eyre::Result<Vec<TailscalePeer>> {
    let value: serde_json::Value = serde_json::from_slice(bytes)?;
    let mut peers = Vec::new();
    if let Some(entries) = value.get("Peer").and_then(|peer| peer.as_object()) {
        for peer in entries.values() {
            let dns_name = peer
                .get("DNSName")
                .and_then(|name| name.as_str())
                .map(|name| name.trim_end_matches('.').to_owned())
                .filter(|name| !name.is_empty());
            let host_name = peer
                .get("HostName")
                .and_then(|name| name.as_str())
                .filter(|name| !name.is_empty());
            let name = host_name
                .or(dns_name.as_deref())
                .unwrap_or("tailscale-peer")
                .to_owned();
            let ips: Vec<String> = peer
                .get("TailscaleIPs")
                .and_then(|ips| ips.as_array())
                .map(|ips| {
                    ips.iter()
                        .filter_map(|ip| ip.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            peers.push(TailscalePeer {
                registry_name: registry_name(&name),
                name,
                dns_name,
                os: peer.get("OS").and_then(|os| os.as_str()).map(str::to_owned),
                online: peer
                    .get("Online")
                    .and_then(|online| online.as_bool())
                    .unwrap_or(false),
                ips,
                tags: peer
                    .get("Tags")
                    .and_then(|tags| tags.as_array())
                    .map(|tags| {
                        tags.iter()
                            .filter_map(|tag| tag.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default(),
            });
        }
    }
    peers.sort_by(|left, right| left.registry_name.cmp(&right.registry_name));
    Ok(peers)
}

fn parse_tailscale_status_btree(bytes: &[u8]) -> eyre::Result<Vec<TailscalePeer>> {
    #[derive(Deserialize)]
    struct Status<'a> {
        #[serde(rename = "Peer", default, borrow)]
        peers: std::collections::BTreeMap<Cow<'a, str>, Peer<'a>>,
    }

    #[derive(Deserialize)]
    struct Peer<'a> {
        #[serde(rename = "HostName", default, borrow)]
        host_name: Option<Cow<'a, str>>,
        #[serde(rename = "DNSName", default, borrow)]
        dns_name: Option<Cow<'a, str>>,
        #[serde(rename = "OS", default, borrow)]
        os: Option<Cow<'a, str>>,
        #[serde(rename = "Online", default)]
        online: bool,
        #[serde(rename = "TailscaleIPs", default, borrow)]
        ips: Vec<Cow<'a, str>>,
        #[serde(rename = "Tags", default, borrow)]
        tags: Vec<Cow<'a, str>>,
    }

    let status: Status<'_> = serde_json::from_slice(bytes)?;
    let mut peers = Vec::with_capacity(status.peers.len());
    for peer in status.peers.into_values() {
        let dns_name = peer
            .dns_name
            .as_deref()
            .map(|name| name.trim_end_matches('.'))
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
        let host_name = peer.host_name.as_deref().filter(|name| !name.is_empty());
        let name = host_name
            .or(dns_name.as_deref())
            .unwrap_or("tailscale-peer")
            .to_owned();
        peers.push(TailscalePeer {
            registry_name: registry_name(&name),
            name,
            dns_name,
            os: peer.os.as_deref().map(str::to_owned),
            online: peer.online,
            ips: peer.ips.iter().map(|ip| ip.as_ref().to_owned()).collect(),
            tags: peer
                .tags
                .iter()
                .map(|tag| tag.as_ref().to_owned())
                .collect(),
        });
    }
    peers.sort_by(|left, right| left.registry_name.cmp(&right.registry_name));
    Ok(peers)
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap()
}

fn fixture(peer_count: usize, unknown_fields: bool, escaped_unicode: bool) -> Vec<u8> {
    let mut peers = Vec::with_capacity(peer_count);
    for index in 0..peer_count {
        let host_json = if escaped_unicode && index % 5 == 0 {
            format!("\"caf\\u00e9 box {index}\"")
        } else if index % 7 == 0 {
            json_string(&format!("Worker Box {index}"))
        } else {
            json_string(&format!("worker-{index}"))
        };
        let dns = json_string(&format!("worker-{index}.tailnet.ts.net."));
        let os = if unknown_fields && index % 17 == 0 {
            "null".into()
        } else {
            json_string(match index % 4 {
                0 => "linux",
                1 => "macos",
                2 => "windows",
                _ => "freebsd",
            })
        };
        let online = if index % 9 == 0 { "false" } else { "true" };
        let ips = if index % 13 == 0 {
            format!("[\"fd7a:115c:a1e0::{index:x}\"]")
        } else {
            format!(
                "[\"100.{}.{}.{}\"{}]",
                64 + (index % 32),
                (index / 32) % 256,
                index % 256,
                if index % 3 == 0 {
                    format!(", \"fd7a:115c:a1e0::{index:x}\"")
                } else {
                    String::new()
                }
            )
        };
        let tags = if index % 4 == 0 {
            "[\"tag:server\", \"tag:linux\"]"
        } else if index % 4 == 1 {
            "[\"tag:server\"]"
        } else {
            "[]"
        };
        let mut fields = vec![
            ("HostName", host_json),
            ("DNSName", dns),
            ("OS", os),
            ("Online", online.into()),
            ("TailscaleIPs", ips),
        ];
        if index % 3 != 2 {
            fields.push(("Tags", tags.into()));
        }
        if unknown_fields {
            let unknown = format!(
                "{{\"rxBytes\":{},\"txBytes\":{},\"relay\":\"sfo\",\"addresses\":[{}]}}",
                index * 17,
                index * 31,
                json_string(&format!("unknown-{index}"))
            );
            match index % 3 {
                0 => fields.insert(0, ("PeerAPIURL", unknown)),
                1 => fields.push(("PeerAPIURL", unknown)),
                _ => fields.insert(3, ("PeerAPIURL", unknown)),
            }
            fields.insert(
                fields.len().min(2 + (index % (fields.len() + 1))),
                ("Expired", "false".into()),
            );
        }
        if index % 2 == 1 {
            fields.reverse();
        }
        let body = fields
            .into_iter()
            .map(|(key, value)| format!("\"{key}\":{value}"))
            .collect::<Vec<_>>()
            .join(",");
        peers.push(format!("\"nodekey:{index}\":{{{body}}}"));
    }
    let peers = peers.join(",");
    let status = if unknown_fields {
        format!(
            "{{\"Version\":\"1.90.0\",\"TUN\":true,\"Peer\":{{{peers}}},\"Self\":{{\"HostName\":\"local\",\"Online\":true,\"Addrs\":[\"100.64.0.1/32\"]}},\"Magic\":\"unknown\"}}"
        )
    } else {
        format!("{{\"Peer\":{{{peers}}}}}")
    };
    status.into_bytes()
}

#[derive(Clone, Copy, Default)]
struct Measurement {
    nanoseconds: f64,
    allocations: f64,
    bytes_allocated: f64,
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_unstable_by(|left, right| left.total_cmp(right));
    values[values.len() / 2]
}

fn measure<T>(iterations: usize, mut operation: impl FnMut() -> T) -> Measurement {
    black_box(operation());
    let mut samples = Vec::new();
    for _ in 0..3 {
        let mut total = Measurement::default();
        for _ in 0..iterations {
            let region = Region::new(GLOBAL);
            let started = Instant::now();
            let output = operation();
            total.nanoseconds += started.elapsed().as_nanos() as f64;
            let stats = region.change();
            total.allocations += stats.allocations as f64;
            total.bytes_allocated += stats.bytes_allocated as f64;
            black_box(output);
        }
        samples.push(Measurement {
            nanoseconds: total.nanoseconds / iterations as f64,
            allocations: total.allocations / iterations as f64,
            bytes_allocated: total.bytes_allocated / iterations as f64,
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
    Measurement {
        nanoseconds: median(&mut nanoseconds),
        allocations: median(&mut allocations),
        bytes_allocated: median(&mut bytes_allocated),
    }
}

struct Comparison {
    baseline: Measurement,
    btree: Measurement,
    streaming: Measurement,
    discovery: Measurement,
    warm: Measurement,
    memoized: Measurement,
}

fn print_comparison(
    fixture_name: &str,
    bytes: &[u8],
    iterations: usize,
    cache_bytes: usize,
    comparison: Comparison,
) {
    let Comparison {
        baseline,
        btree,
        streaming,
        discovery,
        warm,
        memoized,
    } = comparison;
    println!(
        "{fixture_name}: input_bytes={} cache_bytes={cache_bytes} cache_size_reduction={:.1}x iterations={iterations}x3 value_ns={:.0} full_stream_ns={:.0} discovery_ns={:.0} warm_ns={:.0} memoized_ns={:.0} cold_speedup={:.1}x warm_speedup={:.1}x memoized_speedup={:.1}x discovery_vs_full={:.2}x value_allocs={:.1} btree_allocs={:.1} full_stream_allocs={:.1} discovery_allocs={:.1} warm_allocs={:.1} memoized_allocs={:.1} allocation_count_reduction={:.1}x warm_allocation_count_reduction={:.1}x memoized_allocation_count_reduction={:.1}x value_bytes={:.0} btree_bytes={:.0} full_stream_bytes={:.0} discovery_bytes={:.0} warm_bytes={:.0} memoized_bytes={:.0} allocation_byte_reduction={:.1}x warm_allocation_byte_reduction={:.1}x memoized_allocation_byte_reduction={:.1}x",
        bytes.len(),
        bytes.len() as f64 / cache_bytes.max(1) as f64,
        baseline.nanoseconds,
        streaming.nanoseconds,
        discovery.nanoseconds,
        warm.nanoseconds,
        memoized.nanoseconds,
        baseline.nanoseconds / discovery.nanoseconds,
        baseline.nanoseconds / warm.nanoseconds,
        baseline.nanoseconds / memoized.nanoseconds.max(1.0),
        streaming.nanoseconds / discovery.nanoseconds,
        baseline.allocations,
        btree.allocations,
        streaming.allocations,
        discovery.allocations,
        warm.allocations,
        memoized.allocations,
        baseline.allocations / discovery.allocations.max(1.0),
        baseline.allocations / warm.allocations.max(1.0),
        baseline.allocations / memoized.allocations.max(1.0),
        baseline.bytes_allocated,
        btree.bytes_allocated,
        streaming.bytes_allocated,
        discovery.bytes_allocated,
        warm.bytes_allocated,
        memoized.bytes_allocated,
        baseline.bytes_allocated / discovery.bytes_allocated.max(1.0),
        baseline.bytes_allocated / warm.bytes_allocated.max(1.0),
        baseline.bytes_allocated / memoized.bytes_allocated.max(1.0),
    );
}

fn main() {
    let fixtures = [
        ("small_plain", fixture(8, false, false), 5_000),
        ("mixed_realistic", fixture(128, true, true), 700),
        ("large_busy_tailnet", fixture(1_024, true, true), 80),
    ];
    for (name, bytes, iterations) in fixtures {
        let expected = parse_tailscale_status(&bytes).unwrap();
        assert_eq!(parse_tailscale_status_value(&bytes).unwrap(), expected);
        assert_eq!(parse_tailscale_status_btree(&bytes).unwrap(), expected);
        let discovered = parse_tailscale_discovery(&bytes).unwrap();
        assert_eq!(discovered.len(), expected.len());
        for (compact, full) in discovered.iter().zip(&expected) {
            assert_eq!(compact.registry_name, full.registry_name);
            assert_eq!(compact.os.as_deref(), full.os.as_deref());
            assert_eq!(compact.online, full.online);
            assert_eq!(
                compact.preferred_ip.as_deref(),
                full.ips
                    .iter()
                    .find(|ip| ip.parse::<std::net::Ipv4Addr>().is_ok())
                    .or(full.ips.first())
                    .map(String::as_str)
            );
        }
        let cache = encode_tailscale_discovery_cache(chrono::Utc::now(), &discovered, None);
        let roundtrip = decode_tailscale_discovery_cache(&cache).unwrap();
        assert_eq!(roundtrip.peers.len(), discovered.len());
        assert_eq!(
            roundtrip.peers[0].registry_name,
            discovered[0].registry_name
        );
        let owned_roundtrip = decode_tailscale_discovery_cache_owned(&cache).unwrap();
        assert_eq!(owned_roundtrip.peers, discovered);
        let baseline = measure(iterations, || {
            parse_tailscale_status_value(black_box(&bytes)).unwrap()
        });
        let btree = measure(iterations, || {
            parse_tailscale_status_btree(black_box(&bytes)).unwrap()
        });
        let streaming = measure(iterations, || {
            parse_tailscale_status(black_box(&bytes)).unwrap()
        });
        let discovery = measure(iterations, || {
            parse_tailscale_discovery(black_box(&bytes)).unwrap()
        });
        let warm = measure(iterations, || {
            decode_tailscale_discovery_cache_owned(black_box(&cache))
                .unwrap()
                .peers
        });
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.data).unwrap();
        std::fs::write(paths.data.join("tailscale-discovery-cache.bin"), &cache).unwrap();
        let discovery_config = DiscoveryConfig {
            cache_seconds: 60,
            ..DiscoveryConfig::default()
        };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let memoized = measure(iterations, || {
            runtime.block_on(tailscale_status_peers(
                black_box(&paths),
                black_box(&discovery_config),
            ))
        });
        print_comparison(
            name,
            &bytes,
            iterations,
            cache.len(),
            Comparison {
                baseline,
                btree,
                streaming,
                discovery,
                warm,
                memoized,
            },
        );
    }
}

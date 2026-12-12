use hl_core::{
    NodeAccountCapability, NodeAdvertisement, NodeIndex, PlacementRequest, UsageState, UsageWindow,
};
use std::hint::black_box;
use std::time::{Duration, Instant};

fn account(slug: &str, provider: &str, used_pct: f32) -> NodeAccountCapability {
    NodeAccountCapability {
        slug: slug.into(),
        provider: provider.into(),
        usage: Some(UsageState::Fresh(vec![UsageWindow {
            label: "5h".into(),
            used_pct,
            resets_at: None,
        }])),
    }
}

fn nodes(count: usize) -> Vec<NodeAdvertisement> {
    (0..count)
        .map(|index| {
            let mut node = NodeAdvertisement::local(format!("node-{index:05}"));
            node.endpoint =
                (index % 3 != 0).then(|| format!("ssh://builder{:03}.example.com", index % 128));
            node.online = index % 97 != 0;
            node.os = match index % 17 {
                0 => "macos".into(),
                1 => "windows".into(),
                _ => "linux".into(),
            };
            node.arch = if index % 5 == 0 { "aarch64" } else { "x86_64" }.into();
            if index % 2 == 0 {
                node.tags.insert("linux".into());
            }
            if index % 8 == 0 {
                node.tags.insert("batch".into());
            }
            if index % 257 == 0 {
                node.tags.insert("pinpoint".into());
            }
            if index % 16 == 0 {
                node.tags.insert("gpu".into());
            }
            if index % 4 == 0 {
                node.repos.insert("hyperlattice".into());
            }
            if index % 11 == 0 {
                node.repos.insert("infra".into());
            }
            if index % 3 != 0 {
                node.accounts
                    .push(account("codex-main", "codex", 10.0 + (index % 70) as f32));
            }
            if index % 7 == 0 {
                node.accounts
                    .push(account("claude-main", "claude", 20.0 + (index % 50) as f32));
            }
            node.max_concurrency = 2 + (index % 5) as u32;
            node.active_turns = index as u32 % node.max_concurrency;
            node.cpu_load = ((index % 80) as f32) / 100.0;
            node.memory_load = ((index % 60) as f32) / 100.0;
            node
        })
        .collect()
}

fn request(requirements: &[&str]) -> PlacementRequest {
    let mut request = PlacementRequest::default();
    for requirement in requirements {
        request.parse_requirement(requirement).unwrap();
    }
    request
}

fn quota(node: &NodeAdvertisement, provider: Option<&str>) -> Option<f32> {
    node.accounts
        .iter()
        .filter(|account| provider.is_none_or(|provider| account.provider == provider))
        .filter_map(|account| account.usage.as_ref())
        .filter_map(|usage| {
            let windows = usage.windows();
            (!windows.is_empty()).then(|| {
                windows
                    .iter()
                    .map(|window| (100.0 - window.used_pct).clamp(0.0, 100.0))
                    .min_by(f32::total_cmp)
                    .unwrap_or(0.0)
            })
        })
        .max_by(f32::total_cmp)
}

fn naive_select(nodes: &[NodeAdvertisement], request: &PlacementRequest) -> Option<usize> {
    let mut best: Option<(usize, f32, f32, f32, f32)> = None;
    for (index, node) in nodes.iter().enumerate() {
        if request.require_online && !node.online
            || node.active_turns >= node.max_concurrency
            || request.tags.iter().any(|tag| {
                !node
                    .tags
                    .iter()
                    .any(|value| value.eq_ignore_ascii_case(tag))
            })
            || request.repos.iter().any(|repo| {
                !node
                    .repos
                    .iter()
                    .any(|value| value.eq_ignore_ascii_case(repo))
            })
            || request
                .os
                .as_ref()
                .is_some_and(|os| !node.os.eq_ignore_ascii_case(os))
            || request
                .arch
                .as_ref()
                .is_some_and(|arch| !node.arch.eq_ignore_ascii_case(arch))
            || request.account.as_ref().is_some_and(|account| {
                !node
                    .accounts
                    .iter()
                    .any(|entry| entry.slug.eq_ignore_ascii_case(account))
            })
            || request.provider.as_ref().is_some_and(|provider| {
                !node
                    .accounts
                    .iter()
                    .any(|entry| entry.provider.eq_ignore_ascii_case(provider))
            })
        {
            continue;
        }
        let quota = quota(node, request.provider.as_deref());
        if let Some(required) = request.min_quota_headroom_pct
            && quota.is_none_or(|headroom| headroom < required)
        {
            continue;
        }
        let concurrency = node.active_turns as f32 / node.max_concurrency as f32;
        let candidate = (
            index,
            quota.unwrap_or(-1.0),
            concurrency,
            node.cpu_load,
            node.memory_load,
        );
        best = match best {
            None => Some(candidate),
            Some(current)
                if candidate.1 > current.1
                    || (candidate.1 == current.1
                        && (candidate.2 < current.2
                            || (candidate.2 == current.2
                                && (candidate.3 < current.3
                                    || (candidate.3 == current.3
                                        && candidate.4 < current.4))))) =>
            {
                Some(candidate)
            }
            Some(current) => Some(current),
        };
    }
    best.map(|(index, ..)| index)
}

fn logical_advertisement_bytes(nodes: &[NodeAdvertisement]) -> usize {
    std::mem::size_of_val(nodes)
        + nodes
            .iter()
            .map(|node| {
                std::mem::size_of::<NodeAdvertisement>()
                    + node.name.len()
                    + node.endpoint.as_ref().map_or(0, |value| value.len())
                    + node.os.len()
                    + node.arch.len()
                    + node
                        .tags
                        .iter()
                        .map(|value| value.len() + 64)
                        .sum::<usize>()
                    + node
                        .repos
                        .iter()
                        .map(|value| value.len() + 64)
                        .sum::<usize>()
                    + node
                        .accounts
                        .iter()
                        .map(|account| {
                            std::mem::size_of::<NodeAccountCapability>()
                                + account.slug.len()
                                + account.provider.len()
                                + 96
                        })
                        .sum::<usize>()
            })
            .sum::<usize>()
}

fn naive_scan_bytes(nodes: &[NodeAdvertisement], request: &PlacementRequest) -> usize {
    nodes
        .iter()
        .map(|node| {
            32 + node
                .tags
                .iter()
                .filter(|value| {
                    request
                        .tags
                        .iter()
                        .any(|tag| tag == &value.to_ascii_lowercase())
                })
                .map(|value| value.len() + 64)
                .sum::<usize>()
                + node
                    .repos
                    .iter()
                    .filter(|value| {
                        request
                            .repos
                            .iter()
                            .any(|repo| repo == &value.to_ascii_lowercase())
                    })
                    .map(|value| value.len() + 64)
                    .sum::<usize>()
                + if request.provider.is_some() || request.account.is_some() {
                    node.accounts.len() * std::mem::size_of::<NodeAccountCapability>()
                } else {
                    0
                }
        })
        .sum()
}

fn time_selection(rounds: usize, mut select: impl FnMut() -> Option<usize>) -> (Duration, usize) {
    let mut checksum = 0usize;
    let start = Instant::now();
    for _ in 0..rounds {
        checksum += black_box(select()).unwrap_or(usize::MAX);
    }
    (start.elapsed() / rounds as u32, checksum)
}

fn bench_scenario(
    label: &str,
    nodes: &[NodeAdvertisement],
    index: &NodeIndex,
    requirements: &[&str],
) {
    let request = request(requirements);
    let rounds = 2_000;
    let (indexed_time, indexed_checksum) =
        time_selection(rounds, || black_box(index.select(black_box(&request))));
    let (naive_time, naive_checksum) = time_selection(rounds, || {
        black_box(naive_select(black_box(nodes), black_box(&request)))
    });
    assert_eq!(indexed_checksum, naive_checksum);
    let naive_memory = naive_scan_bytes(nodes, &request);
    let indexed_memory = index.scan_memory_estimate(&request);
    let speedup = naive_time.as_secs_f64() / indexed_time.as_secs_f64().max(1e-9);
    println!(
        "{label}: indexed={indexed_time:?}/op naive={naive_time:?}/op speedup={speedup:.1}x indexed_scan_memory={indexed_memory}B naive_scan_memory={naive_memory}B scan_memory_reduction={:.1}x",
        naive_memory as f64 / indexed_memory.max(1) as f64
    );
}

fn main() {
    let nodes = nodes(20_000);
    let index = NodeIndex::build(&nodes).unwrap();
    let logical = logical_advertisement_bytes(&nodes);
    let compact = index.memory_estimate();
    println!(
        "nodes=20000 logical_advertisement_bytes={logical} compact_index_bytes={compact} retained_reduction={:.1}x",
        logical as f64 / compact as f64
    );
    bench_scenario(
        "selective mixed constraints",
        &nodes,
        &index,
        &[
            "tag:pinpoint",
            "repo:hyperlattice",
            "provider:codex",
            "quota:20",
        ],
    );
    bench_scenario(
        "medium batch constraints",
        &nodes,
        &index,
        &["tag:batch", "repo:hyperlattice", "provider:codex"],
    );
    bench_scenario("broad os-only constraint", &nodes, &index, &["tag:linux"]);
}

use hl_core::{
    NodeAccountCapability, NodeAdvertisement, NodeIndex, PlacementRequest, UsageState, UsageWindow,
};
use std::hint::black_box;
use std::time::{Duration, Instant};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, upper: u64) -> u64 {
        self.next() % upper
    }

    fn chance(&mut self, numerator: u64, denominator: u64) -> bool {
        self.below(denominator) < numerator
    }

    fn f32(&mut self) -> f32 {
        (self.below(1_000_000) as f32) / 1_000_000.0
    }
}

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

fn generate_nodes(count: usize, seed: u64) -> Vec<NodeAdvertisement> {
    let mut rng = Rng(seed);
    (0..count)
        .map(|index| {
            let mut node = NodeAdvertisement::local(format!("node-{index:05}"));
            node.online = rng.chance(98, 100);
            node.os = match rng.below(100) {
                0..=84 => "linux".into(),
                85..=94 => "macos".into(),
                _ => "windows".into(),
            };
            node.arch = if rng.chance(4, 5) {
                "x86_64"
            } else {
                "aarch64"
            }
            .into();
            if rng.chance(60, 100) {
                node.tags.insert("linux".into());
            }
            if rng.chance(12, 100) {
                node.tags.insert("batch".into());
            }
            if rng.chance(4, 1000) {
                node.tags.insert("pinpoint".into());
            }
            if rng.chance(8, 100) {
                node.tags.insert("gpu".into());
            }
            if rng.chance(35, 100) {
                node.repos.insert("hyperlattice".into());
            }
            if rng.chance(12, 100) {
                node.repos.insert("infra".into());
            }
            if rng.chance(70, 100) {
                node.accounts.push(account(
                    "codex-main",
                    "codex",
                    (rng.f32() * 85.0 * 10.0).round() / 10.0,
                ));
            }
            if rng.chance(18, 100) {
                node.accounts.push(account(
                    "claude-main",
                    "claude",
                    (rng.f32() * 85.0 * 10.0).round() / 10.0,
                ));
            }
            node.max_concurrency = 2 + rng.below(7) as u32;
            node.active_turns = rng.below(node.max_concurrency as u64 + 1) as u32;
            node.cpu_load = (rng.f32() * 100.0).round() / 100.0;
            node.memory_load = (rng.f32() * 100.0).round() / 100.0;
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

fn account_usable(account: &NodeAccountCapability) -> bool {
    !matches!(account.usage, Some(UsageState::SignedOut))
}

fn quota(
    node: &NodeAdvertisement,
    account_selector: Option<&str>,
    provider: Option<&str>,
) -> Option<f32> {
    node.accounts
        .iter()
        .filter(|account| account_usable(account))
        .filter(|account| {
            account_selector.is_none_or(|selector| account.slug.eq_ignore_ascii_case(selector))
        })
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

fn naive_better(
    nodes: &[NodeAdvertisement],
    candidate: (usize, f32, f32, f32, f32),
    current: (usize, f32, f32, f32, f32),
) -> bool {
    if candidate.1 != current.1 {
        return candidate.1 > current.1;
    }
    if candidate.2 != current.2 {
        return candidate.2 < current.2;
    }
    if candidate.3 != current.3 {
        return candidate.3 < current.3;
    }
    if candidate.4 != current.4 {
        return candidate.4 < current.4;
    }
    nodes[candidate.0].name < nodes[current.0].name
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
                    .any(|entry| account_usable(entry) && entry.slug.eq_ignore_ascii_case(account))
            })
            || request.provider.as_ref().is_some_and(|provider| {
                !node.accounts.iter().any(|entry| {
                    account_usable(entry) && entry.provider.eq_ignore_ascii_case(provider)
                })
            })
        {
            continue;
        }
        let quota = quota(
            node,
            request.account.as_deref(),
            request.provider.as_deref(),
        );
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
            Some(current) if naive_better(nodes, candidate, current) => Some(candidate),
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

fn time_operation<T>(rounds: usize, mut operation: impl FnMut() -> T) -> Duration {
    let start = Instant::now();
    for _ in 0..rounds {
        black_box(operation());
    }
    start.elapsed() / rounds as u32
}

fn print_result(
    label: &str,
    indexed_time: Duration,
    naive_time: Duration,
    indexed_memory: usize,
    naive_memory: usize,
) {
    let speedup = naive_time.as_secs_f64() / indexed_time.as_secs_f64().max(1e-9);
    println!(
        "{label}: indexed={indexed_time:?}/op naive={naive_time:?}/op speedup={speedup:.1}x indexed_logical_scan={indexed_memory}B naive_logical_scan={naive_memory}B scan_memory_reduction={:.1}x",
        naive_memory as f64 / indexed_memory.max(1) as f64
    );
}

fn bench_scenario(
    label: &str,
    nodes: &[NodeAdvertisement],
    index: &NodeIndex,
    requirements: &[&str],
) {
    let request = request(requirements);
    assert_eq!(index.select(&request), naive_select(nodes, &request));
    let rounds = 2_000;
    let (indexed_time, indexed_checksum) =
        time_selection(rounds, || black_box(index.select(black_box(&request))));
    let (naive_time, naive_checksum) = time_selection(rounds, || {
        black_box(naive_select(black_box(nodes), black_box(&request)))
    });
    assert_eq!(indexed_checksum, naive_checksum);
    print_result(
        label,
        indexed_time,
        naive_time,
        index.scan_memory_estimate(&request),
        naive_scan_bytes(nodes, &request),
    );
}

fn bench_rotating(nodes: &[NodeAdvertisement], index: &NodeIndex, scenarios: &[&[&str]]) {
    let requests: Vec<_> = scenarios.iter().map(|scenario| request(scenario)).collect();
    for request in &requests {
        assert_eq!(index.select(request), naive_select(nodes, request));
    }
    let rounds = 4_000;
    let mut indexed_rotation = 0usize;
    let (indexed_time, indexed_checksum) = time_selection(rounds, || {
        let request = &requests[indexed_rotation % requests.len()];
        indexed_rotation += 1;
        black_box(index.select(black_box(request)))
    });
    let mut naive_rotation = 0usize;
    let (naive_time, naive_checksum) = time_selection(rounds, || {
        let request = &requests[naive_rotation % requests.len()];
        naive_rotation += 1;
        black_box(naive_select(black_box(nodes), black_box(request)))
    });
    assert_eq!(indexed_checksum, naive_checksum);
    let indexed_memory = requests
        .iter()
        .map(|request| index.scan_memory_estimate(request))
        .sum::<usize>()
        / requests.len();
    let naive_memory = requests
        .iter()
        .map(|request| naive_scan_bytes(nodes, request))
        .sum::<usize>()
        / requests.len();
    print_result(
        "rotating mixed workload",
        indexed_time,
        naive_time,
        indexed_memory,
        naive_memory,
    );
}

fn node_count() -> usize {
    let argument = std::env::args().nth(1);
    if matches!(argument.as_deref(), Some("--help" | "-h")) {
        println!("Usage: placement_bench [node-count|--nodes=node-count] (default: 20000)");
        std::process::exit(0);
    }
    let Some(value) = argument
        .as_deref()
        .map(|value| value.strip_prefix("--nodes=").unwrap_or(value))
    else {
        return 20_000;
    };
    value
        .parse::<usize>()
        .unwrap_or_else(|_| panic!("invalid node count {value:?}"))
}

fn main() {
    let node_count = node_count();
    let nodes = generate_nodes(node_count, 0x5eed_d15e_5eed_d15e);
    let build_start = Instant::now();
    let index = NodeIndex::build(&nodes).unwrap();
    let build_time = build_start.elapsed();
    let logical = logical_advertisement_bytes(&nodes);
    let compact = index.memory_estimate();
    println!(
        "nodes={} logical_advertisement_bytes={logical} compact_index_bytes={compact} retained_reduction={:.1}x build_time={build_time:?} build_ns_per_node={:.1}",
        nodes.len(),
        logical as f64 / compact as f64,
        build_time.as_nanos() as f64 / nodes.len() as f64,
    );
    let mut successful_request = request(&["tag:batch", "repo:hyperlattice", "provider:codex"]);
    successful_request.tie_seed = Some(0x5eed);
    let detailed_decision = index.place(&successful_request).decision;
    let fast_decision = index.select_decision(&successful_request);
    assert_eq!(detailed_decision, fast_decision);
    let detailed_time = time_operation(100, || {
        black_box(index.place(black_box(&successful_request)))
    });
    let fast_time = time_operation(100, || {
        black_box(index.select_decision(black_box(&successful_request)))
    });
    println!(
        "successful launch decision: detailed_outcome={detailed_time:?}/op fast_decision={fast_time:?}/op speedup={:.1}x",
        detailed_time.as_secs_f64() / fast_time.as_secs_f64().max(1e-9),
    );
    let detailed_total = time_operation(10, || {
        let index = NodeIndex::build(black_box(&nodes)).unwrap();
        black_box(index.place(black_box(&successful_request)))
    });
    let fast_total = time_operation(10, || {
        let index = NodeIndex::build(black_box(&nodes)).unwrap();
        black_box(index.select_decision(black_box(&successful_request)))
    });
    println!(
        "successful launch build+decision: detailed_outcome={detailed_total:?}/op fast_decision={fast_total:?}/op speedup={:.1}x",
        detailed_total.as_secs_f64() / fast_total.as_secs_f64().max(1e-9),
    );
    let selective = &[
        "tag:pinpoint",
        "repo:hyperlattice",
        "provider:codex",
        "quota:20",
    ];
    let medium = &["tag:batch", "repo:hyperlattice", "provider:codex"];
    let broad = &["tag:linux"];
    let saturated = &["tag:linux", "provider:codex", "quota:99"];
    let exact_account = &[
        "tag:batch",
        "repo:hyperlattice",
        "account:codex-main",
        "provider:codex",
    ];
    let absent = &["tag:no-such-capability", "provider:codex"];
    for validation_seed in [1_u64, 2, 3] {
        let validation_nodes = generate_nodes(2_000, validation_seed);
        let validation_index = NodeIndex::build(&validation_nodes).unwrap();
        let validation_scenarios: &[&[&str]] =
            &[selective, medium, broad, saturated, exact_account, absent];
        for requirements in validation_scenarios {
            let validation_request = request(requirements);
            assert_eq!(
                validation_index.select(&validation_request),
                naive_select(&validation_nodes, &validation_request),
                "seed {validation_seed} requirements {requirements:?}"
            );
        }
    }
    bench_scenario("selective mixed constraints", &nodes, &index, selective);
    bench_scenario("medium batch constraints", &nodes, &index, medium);
    bench_scenario("broad tag-only constraint", &nodes, &index, broad);
    bench_scenario("adversarial high-quota scan", &nodes, &index, saturated);
    bench_scenario(
        "exact account-provider constraints",
        &nodes,
        &index,
        exact_account,
    );
    bench_scenario("absent capability constraint", &nodes, &index, absent);
    bench_rotating(
        &nodes,
        &index,
        &[selective, medium, broad, saturated, absent],
    );
}

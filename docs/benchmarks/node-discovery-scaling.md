# Automatic node-discovery scaling benchmark

## Scope

This benchmark isolates host-side target construction and memoized Tailscale peer reuse in `hyperlattice nodes`. It does not include live network probing, mux transport time, or operator terminal rendering.

Baseline: `78cd7389` (`main` before this branch). The measured target-planning path is unchanged by the later compact node-status transport merge, so the comparison remains scoped to the host-side changes in this PR.

## Method

Temporary release-mode unit benchmark, not committed:

- synthetic cached Tailscale peer sets with unique endpoints and names;
- discovery enabled, static port, and probe timeout fixed across runs;
- repeated calls to `node_target_plan` against the same cache;
- 20 iterations at 100 and 1,000 peers; 3 iterations at 10,000 and 25,000 peers;
- reported times are average milliseconds per planning call.

The stress sizes are intentionally much larger than a typical Tailnet. They are useful for exposing asymptotic duplicate-scan behavior, but their speedup ratios should not be interpreted as fixed real-world latency improvements.

## Results

| Cached Tailscale peers | Baseline avg | PR avg | Relative time | Speedup |
| ---: | ---: | ---: | ---: | ---: |
| 100 | 0.159 ms | 0.062 ms | 39.0% | 2.56x |
| 1,000 | 7.602 ms | 0.457 ms | 6.0% | 16.64x |
| 10,000 | 931.263 ms | 29.559 ms | 3.2% | 31.51x |
| 25,000 | 4,276.727 ms | 38.902 ms | 0.9% | 109.93x |

## Interpretation

The baseline rescanned all already-planned targets for registry-shadow and discovered-name checks. At 25,000 synthetic peers that quadratic scan dominates target construction. The PR uses hash-indexed target names, static names, endpoint indexes, and shared cached peer vectors, so the measured path scales approximately linearly after cache warm-up.

Because the advantage is asymptotic, the 109.93x figure is a stress-test result at 25,000 peers, not a claim that ordinary inventories are universally 100x faster. Small inventories remain dominated by cache freshness, process I/O, mux RTTs, and probing concurrency.

Memory is improved qualitatively by sharing one `Arc<Vec<TailscalePeer>>` across concurrent callers rather than deep-copying cached peer vectors, and by reusing compact node identity transport already present on `main`. This benchmark does not claim a 100x memory reduction.

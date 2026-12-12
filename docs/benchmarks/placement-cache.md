# Automatic placement cache benchmark

Measured on 2026-12-12 with the committed `remote_shell::tests::auto_selection_cached_placement_benchmark` harness:

```
cargo test -p hyperlattice remote_shell::tests::auto_selection_cached_placement_benchmark --lib -- --ignored --nocapture
```

The harness runs a loopback mux daemon as an eligible builder. The degraded case adds a blackholed `192.0.2.1` target, representing a host that does not refuse its TCP connection quickly. Cached selections use a complete fresh compressed node probe cache; live selections delete the cache and use the existing concurrent probe path. Cached timings are medians of 10 runs. These timings come from the debug test binary and include one selected-host connection/status validation in the cached path. The mux client pool is warm for most cached iterations and for the corresponding live measurement, matching repeated interactive use.

| Scenario | Cached selection | Live probe selection | Speedup |
| --- | ---: | ---: | ---: |
| One healthy loopback host | 0.202 ms | 0.248 ms | 1.22x |
| One healthy host plus one blackholed host | 0.184 ms | 3002.755 ms | 16327.48x |

The degraded case is a tail-latency scenario, not a universal speedup claim. Its 3.0 second live time is the existing selection deadline while waiting for the blackholed target. In an all-healthy loopback cluster, live probing is already fast and the cache gives only a small latency improvement; there is no universal 100x latency win. The large benefit is tail latency and reduced probe fan-out. The cache path also reduces simultaneous probe connections from every eligible target to the single selected target, while keeping the live fan-out path as the fallback for missing, stale, or incomplete cache entries.

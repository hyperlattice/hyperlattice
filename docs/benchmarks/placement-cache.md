# Automatic placement cache benchmark

Measured on 2026-12-12 with the committed `remote_shell::tests::auto_selection_cached_placement_benchmark` harness:

```
cargo test -p hyperlattice remote_shell::tests::auto_selection_cached_placement_benchmark --lib -- --ignored --nocapture
```

The harness runs a loopback mux daemon as an eligible builder. The degraded case adds a loopback TCP listener that accepts connections but never answers, representing a host that does not refuse or complete its mux handshake quickly. Cached selections use a complete fresh compressed node probe cache; live selections delete the cache and use the existing concurrent probe path. Cached timings are medians of 10 runs; live timings are medians of 3 degraded runs or 10 healthy runs. These timings come from the debug test binary and include one selected-host connection/status validation in the cached path. The mux client pool is warm for most cached iterations and for the corresponding live measurement, matching repeated interactive use.

| Scenario | Cached selection | Live probe selection | Speedup |
| --- | ---: | ---: | ---: |
| One healthy loopback host | 0.199 ms | 0.171 ms | 0.86x |
| One healthy host plus one blackholed host | 0.286 ms | 3002.755 ms | 10491.00x |

The degraded case is a tail-latency scenario, not a universal speedup claim. Its 3.0 second live time is the existing selection deadline while waiting for the blackholed target. In an all-healthy warm loopback cluster, live probing is already fast and the measured cache path is merely comparable (0.86x here, within run-to-run noise); there is no universal latency win. The large benefit is tail latency and reduced probe fan-out. The cache path also reduces simultaneous probe connections from every eligible target to the single selected target, while keeping the live fan-out path as the fallback for missing, stale, or incomplete cache entries. If the cached selection itself stalls during validation, live fan-out starts after a short RTT-derived grace period and races validation instead of waiting for validation to time out first.

## Cache scan memory

The committed `node_cache_bench` example also compares the previous materialize-then-scan cache read with the streaming scan used by automatic placement. Both variants read the same compressed cache file in release mode; the materializing baseline reads the file into memory and decodes every `NodeReport` before scanning, while the streaming path decodes one lightweight placement entry at a time from the lz4 frame. Peak memory is a sampled allocation watermark, so it is approximate rather than a strict RSS bound.

| Cached node reports | Materializing scan | Streaming scan | Scan speedup | Peak-memory reduction |
| ---: | ---: | ---: | ---: | ---: |
| 100 | 258.0 us / 198.8 KiB peak | 165.0 us / 128.2 KiB peak | 1.56x | 1.6x |
| 1,000 | 2530.1 us / 895.2 KiB peak | 1586.3 us / 128.3 KiB peak | 1.60x | 7.0x |
| 5,000 | 13025.3 us / 4399.9 KiB peak | 7965.1 us / 128.3 KiB peak | 1.64x | 34.3x |
| 25,000 | 69995.5 us / 27654.8 KiB peak | 40993.0 us / 128.3 KiB peak | 1.71x | 215.5x |

The memory reduction is asymptotic: small caches do not benefit much because the streaming lz4 decoder has a fixed buffering floor, while the materializing representation grows with cache size. The 215.5x figure is therefore a 25,000-node stress result, not a universal memory claim. Streaming scan latency is only modestly better in this synthetic mixed-source fixture; the main automatic-placement latency win remains avoided network fan-out. At 25,000 reports the lightweight streaming mirror also used 3.52x fewer allocations and 6.41x less gross allocation traffic than materializing full reports.

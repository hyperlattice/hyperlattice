# Node topology cache scaling benchmark

## Scope

This benchmark compares the previous JSON node/topology cache representation with the versioned positional bincode representation compressed as an LZ4 frame. It isolates cache serialization size, encode/decode latency, and allocation traffic. Encode measurements include the streaming borrowed cache adaptors used by the implementation. It does not include Tailscale discovery, mux probing, network latency, terminal rendering, or filesystem writes.

The benchmark harness is `crates/tui/examples/node_cache_bench.rs` and uses varied synthetic static/registry/discovered reports, aliases, tags, offline errors, and 1-8 sessions per host. Allocation bytes are `stats_alloc` allocation traffic, not peak RSS.

## Cache size

| Payload | JSON cache | LZ4-frame bincode cache | Size reduction |
| --- | ---: | ---: | ---: |
| 100 node reports | 52,202 B | 5,597 B | 9.3x |
| 1,000 node reports | 523,604 B | 54,166 B | 9.7x |
| 5,000 node reports | 2,620,535 B | 270,188 B | 9.7x |
| 100 host-session reports | 124,335 B | 20,107 B | 6.2x |
| 1,000 host-session reports | 1,259,004 B | 202,828 B | 6.2x |
| 5,000 host-session reports | 6,300,889 B | 1,014,006 B | 6.2x |

## Decode latency and allocation traffic

| Payload | JSON decode | LZ4-frame decode | Decode speedup | JSON allocation traffic | LZ4-frame allocation traffic |
| --- | ---: | ---: | ---: | ---: | ---: |
| 100 node reports | 297.7 us | 173.4 us | 1.72x | 109.9 KiB | 212.1 KiB |
| 1,000 node reports | 3,102.5 us | 1,789.7 us | 1.73x | 1,017.5 KiB | 971.8 KiB |
| 5,000 node reports | 13,746.5 us | 9,019.6 us | 1.52x | 6,098.0 KiB | 4,756.2 KiB |
| 100 host-session reports | 734.4 us | 513.5 us | 1.43x | 300.2 KiB | 374.3 KiB |
| 1,000 host-session reports | 6,924.4 us | 4,830.4 us | 1.43x | 2,922.6 KiB | 2,624.1 KiB |
| 5,000 host-session reports | 34,875.7 us | 24,155.7 us | 1.44x | 15,984.2 KiB | 14,480.0 KiB |

Small payloads pay fixed streaming-frame overhead, so their allocation traffic is higher even though decode latency still improves. At 1,000-5,000 reports the frame representation lowers allocation traffic by about 5-22% while decoding about 1.4-1.7x faster.

## Encode tradeoff

At 5,000 reports, frame encoding is slower than JSON encoding in isolation (6.71 ms vs 5.07 ms for node reports; 16.46 ms vs 9.67 ms for host-session reports), but allocation traffic drops from 4.0 MiB to 830.2 KiB for node reports and from 8.0 MiB to 1.49 MiB for host-session reports. Cache writes are already dominated by network probing in normal use, while `--cached` reads are latency-sensitive; the implementation therefore favors lower write memory traffic and smaller cache files. The implementation also serializes borrowed cache mirrors rather than deep-copying online reports.

## Host-to-node projection write path

`hosts sessions` and topology refresh also update the node cache. The previous path materialized a deep-cloned `Vec<NodeReport>` before serialization; the current path serializes a borrowed projection directly from `HostSessionsReport` values. Both paths emit byte-identical node caches in the benchmark.

| Payload | Materialized projection | Streaming projection | Latency reduction | Allocation-traffic reduction |
| --- | ---: | ---: | ---: | ---: |
| 100 host-session reports | 259.5 us / 235.9 KiB | 130.6 us / 165.1 KiB | 1.99x | 1.43x |
| 1,000 host-session reports | 2,591.1 us / 959.7 KiB | 1,453.0 us / 249.8 KiB | 1.78x | 3.84x |
| 5,000 host-session reports | 12,890.7 us / 4,403.7 KiB | 7,240.3 us / 851.5 KiB | 1.78x | 5.17x |

The small-payload allocation ratio is lower because fixed streaming-frame buffers dominate; the borrowed projection removes more allocation traffic as report count grows.

These are synthetic serialization measurements, not universal end-to-end speedups. They intentionally avoid claiming a fixed 100x improvement: the large constant win is cache file size, while runtime decode improvement is workload-dependent and much smaller.

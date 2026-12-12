# Node topology cache scaling benchmark

## Scope

This benchmark compares the previous JSON node/topology cache representation with the versioned positional bincode representation compressed as an LZ4 frame. It isolates cache serialization size, encode/decode latency, and allocation traffic. It does not include Tailscale discovery, mux probing, network latency, terminal rendering, or filesystem writes.

The benchmark harness is `crates/tui/examples/node_cache_bench.rs` and uses varied synthetic static/registry/discovered reports, aliases, tags, offline errors, and 1-8 sessions per host. Allocation bytes are `stats_alloc` allocation traffic, not peak RSS.

## Cache size

| Payload | JSON cache | LZ4-frame bincode cache | Size reduction |
| --- | ---: | ---: | ---: |
| 100 node reports | 52,202 B | 5,558 B | 9.4x |
| 1,000 node reports | 523,607 B | 54,132 B | 9.7x |
| 5,000 node reports | 2,620,535 B | 270,139 B | 9.7x |
| 100 host-session reports | 124,335 B | 20,108 B | 6.2x |
| 1,000 host-session reports | 1,259,007 B | 202,798 B | 6.2x |
| 5,000 host-session reports | 6,300,889 B | 1,014,083 B | 6.2x |

## Decode latency and allocation traffic

| Payload | JSON decode | LZ4-frame decode | Decode speedup | JSON allocation traffic | LZ4-frame allocation traffic |
| --- | ---: | ---: | ---: | ---: | ---: |
| 100 node reports | 298.4 us | 177.7 us | 1.68x | 109.9 KiB | 212.1 KiB |
| 1,000 node reports | 2,703.0 us | 1,777.0 us | 1.52x | 1,017.5 KiB | 971.8 KiB |
| 5,000 node reports | 13,618.2 us | 8,901.0 us | 1.53x | 6,098.0 KiB | 4,756.2 KiB |
| 100 host-session reports | 737.3 us | 527.3 us | 1.40x | 300.2 KiB | 374.3 KiB |
| 1,000 host-session reports | 6,818.8 us | 4,855.8 us | 1.40x | 2,922.6 KiB | 2,624.1 KiB |
| 5,000 host-session reports | 34,425.9 us | 24,263.2 us | 1.42x | 15,984.2 KiB | 14,480.0 KiB |

Small payloads pay fixed streaming-frame overhead, so their allocation traffic is higher even though decode latency still improves. At 1,000-5,000 reports the frame representation lowers allocation traffic by about 5-22% while decoding about 1.4-1.7x faster.

## Encode tradeoff

At 5,000 reports, frame encoding is slower than JSON encoding in isolation (6.60 ms vs 4.81 ms for node reports; 16.31 ms vs 9.14 ms for host-session reports), but allocation traffic drops from 4.0 MiB to 829.0 KiB for node reports and from 8.0 MiB to 1.53 MiB for host-session reports. Cache writes are already dominated by network probing in normal use, while `--cached` reads are latency-sensitive; the implementation therefore favors lower write memory traffic and smaller cache files. The implementation also serializes borrowed cache mirrors rather than deep-copying online reports.

These are synthetic serialization measurements, not universal end-to-end speedups. They intentionally avoid claiming a fixed 100x improvement: the large constant win is cache file size, while runtime decode improvement is workload-dependent and much smaller.

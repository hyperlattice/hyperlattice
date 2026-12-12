# Node topology cache scaling benchmark

## Scope

This benchmark compares the previous JSON node/topology cache representation with the versioned positional bincode representation compressed as an LZ4 frame. It isolates cache serialization size, encode/decode latency, and allocation traffic. It does not include Tailscale discovery, mux probing, network latency, terminal rendering, or filesystem writes.

The benchmark harness is `crates/tui/examples/node_cache_bench.rs` and uses varied synthetic static/registry/discovered reports, aliases, tags, offline errors, and 1-8 sessions per host. Allocation bytes are `stats_alloc` allocation traffic, not peak RSS.

## Cache size

| Payload | JSON cache | LZ4-frame bincode cache | Size reduction |
| --- | ---: | ---: | ---: |
| 100 node reports | 50,757 B | 5,591 B | 9.1x |
| 1,000 node reports | 509,038 B | 54,056 B | 9.4x |
| 5,000 node reports | 2,547,696 B | 269,694 B | 9.4x |
| 100 host-session reports | 122,890 B | 19,883 B | 6.2x |
| 1,000 host-session reports | 1,244,435 B | 200,716 B | 6.2x |
| 5,000 host-session reports | 6,228,041 B | 1,003,574 B | 6.2x |

## Decode latency and allocation traffic

| Payload | JSON decode | LZ4-frame decode | Decode speedup | JSON allocation traffic | LZ4-frame allocation traffic |
| --- | ---: | ---: | ---: | ---: | ---: |
| 100 node reports | 299.0 us | 195.5 us | 1.53x | 107.9 KiB | 210.6 KiB |
| 1,000 node reports | 2,740.8 us | 1,791.7 us | 1.53x | 1,001.5 KiB | 956.1 KiB |
| 5,000 node reports | 13,651.7 us | 9,000.1 us | 1.52x | 5,970.0 KiB | 4,756.2 KiB |
| 100 host-session reports | 738.4 us | 521.7 us | 1.42x | 298.2 KiB | 372.8 KiB |
| 1,000 host-session reports | 6,785.2 us | 4,756.7 us | 1.43x | 2,906.6 KiB | 2,608.5 KiB |
| 5,000 host-session reports | 35,066.9 us | 24,408.1 us | 1.44x | 15,856.2 KiB | 14,480.7 KiB |

Small payloads pay fixed streaming-frame overhead, so their allocation traffic is higher even though decode latency still improves. At 1,000-5,000 reports the frame representation lowers allocation traffic by about 5-20% while decoding about 1.4-1.5x faster.

## Encode tradeoff

At 5,000 reports, frame encoding is slower than JSON encoding in isolation (6.67 ms vs 4.63 ms for node reports; 16.36 ms vs 10.13 ms for host-session reports), but allocation traffic drops from 4.0 MiB to 831.7 KiB for node reports and from 8.0 MiB to 1.52 MiB for host-session reports. Cache writes are already dominated by network probing in normal use, while `--cached` reads are latency-sensitive; the implementation therefore favors lower write memory traffic and smaller cache files. The implementation also serializes borrowed cache mirrors rather than deep-copying online reports.

These are synthetic serialization measurements, not universal end-to-end speedups. They intentionally avoid claiming a fixed 100x improvement: the large constant win is cache file size, while runtime decode improvement is workload-dependent and much smaller.

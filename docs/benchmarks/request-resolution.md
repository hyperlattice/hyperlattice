# Shared request-resolution benchmarks

Date: 2026-12-12  
Branch: `atomic-request-resolution`  
Command: `cargo run -q -p hl-engine --release --example request_resolution_bench 2048 50000`

## Method

The benchmark has two parts:

1. **Resolver cost:** exact production `RequestResolver` operations outside the network stack. The representative permission prompt has three options; the representative question has two questions. Live memory is requested allocation bytes still live after 2,048 independently pending requests. Operation cost uses 50,000 insert/validate/remove rounds. `stats_alloc` reports requested bytes, not RSS.
2. **Client-visible latency:** a real loopback remote-engine daemon with real framed client connections. Two clients race valid responses; the measurement starts before the responses are sent and ends when every attached client has received the winning resolution. Permission rounds use 128 measurements with two clients and 64 with eight clients after up to 16 warmup rounds; question rounds use the same shape. This includes command forwarding, validation, journaling, fan-out, and client decode.

The pre-feature daemon had no question-resolution broadcast at all, so there is no meaningful end-to-end baseline latency. The baseline below is the first implementation in this PR, which stored full option/header strings in per-request `HashSet<String>` values. The optimized implementation stores compact 128-bit token hashes in boxed slices and removes entries through a single map entry operation. Those representation changes are input-shape independent rather than tuned to one benchmark fixture.

## Memory and resolver cost

| measurement | first implementation | optimized | improvement |
| --- | ---: | ---: | ---: |
| live bytes per pending permission | 363.47 | 198.47 | 1.83x lower |
| live bytes per pending question | 348.47 | 180.47 | 1.93x lower |
| permission track latency | 193.3 ns | 95.6 ns | 2.02x faster |
| question track latency | 154.0 ns | 90.5 ns | 1.70x faster |
| permission accept latency | 205.9 ns | 115.4 ns | 1.78x faster |
| question accept latency | 199.2 ns | 130.4 ns | 1.53x faster |
| permission track allocation traffic | 170.79 B/op | 69.78 B/op | 2.45x lower |
| question track allocation traffic | 155.79 B/op | 51.78 B/op | 3.01x lower |

Accept operations still allocate about 20 bytes per call because the current exact key type clones the request ID before removal. That cost is below 0.2% of the measured loopback client-visible latency, so it was not optimized further with a more complex raw-entry map.

## Client-visible resolution latency

Median-of-three release runs, with per-run round counts above:

| workload | 2 clients p50 | 8 clients p50 |
| --- | ---: | ---: |
| permission race | 65.22 µs | 88.83 µs |
| question race | 70.81 µs | 103.70 µs |

Across the three runs, two-client p50 stayed within 63.50-72.03 µs and eight-client p50 stayed within 88.81-110.44 µs. p95 values ranged from 94.83-380.54 µs because this in-process multi-threaded loopback benchmark includes Tokio scheduling tail latency; remote-network deployments will be dominated by the network rather than this floor.

Every benchmark round also verifies that exactly one response reaches the engine and that all clients receive the same winning resolution. Raw output is in `request-resolution-rounds.txt`.

Event appends are ordered by a daemon-wide sequencer lock before entering the journal, so client-generated resolution events cannot overtake concurrently produced engine events or make the sequence-indexed journal unsorted.

## Remaining bottleneck

The resolver itself now costs roughly 0.1 µs per operation, while client-visible loopback resolution is roughly 65-104 µs. The remaining latency is almost entirely asynchronous command ingress, event journaling, TCP fan-out, and task scheduling—not the arbitration data structure. Further reducing resolver nanoseconds would be benchmark overfitting without user-visible benefit. A meaningful next optimization would batch or coalesce outbound daemon frames across clients, but that should be benchmarked against a multi-machine deployment rather than only loopback.

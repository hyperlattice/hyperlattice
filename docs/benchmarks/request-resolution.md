# Shared request-resolution benchmarks

Date: 2026-12-12  
Branch: `misplacedorange/atomic-request-resolution`
Commands:

```
cargo run -q -p hl-engine --release --example request_resolution_bench 2048 50000
cargo test -p hyperlattice --release transcript::tests::benchmark_atomic_resolution_application -- --ignored --nocapture
```

## Method

The benchmark has three parts:

1. **Resolver cost:** exact production `RequestResolver` operations outside the network stack. The representative permission prompt has three options; the representative question has two questions. Live memory is requested allocation bytes still live after 2,048 independently pending requests. Operation cost uses 50,000 insert/validate/remove rounds. `stats_alloc` reports requested bytes, not RSS.
2. **Resolution cloning:** 1,024 retained clones of a request ID plus question answers. The `deep` measurement models the previous `String` plus `Vec<(String, String)>` representation; the `shared` measurement uses the production `RequestId` plus `QuestionAnswers` representation. Live bytes are incremental requested heap bytes per clone and exclude the original shared payload.
3. **Client-visible latency:** a real loopback remote-engine daemon with real framed client connections. Two clients race valid responses; the measurement starts before the responses are sent and ends when every attached client has received the winning resolution. Permission rounds use 128 measurements with two clients and 64 with eight clients after up to 16 warmup rounds; question rounds use the same shape. This includes command forwarding, validation, journaling, fan-out, and client decode.

The pre-feature daemon had no question-resolution broadcast at all, so there is no meaningful end-to-end baseline latency. The first implementation stored full option/header strings in per-request `HashSet<String>` values. The hash representation stores compact 128-bit token hashes in boxed slices and removes entries through a single map entry operation. The current representation keeps those hashes and additionally shares request IDs and question-answer payloads with `Arc` allocations. These representation changes are input-shape independent rather than tuned to one benchmark fixture.

## Memory and resolver cost

Median-of-three release runs:

| measurement | first implementation | hash representation | current shared representation | first-to-current change |
| --- | ---: | ---: | ---: | ---: |
| live bytes per pending permission | 363.47 | 198.47 | 202.01 | 1.80x lower |
| live bytes per pending question | 348.47 | 180.47 | 185.97 | 1.87x lower |
| permission track latency | 193.3 ns | 95.6 ns | 77.6 ns | 2.49x faster |
| question track latency | 154.0 ns | 90.5 ns | 74.3 ns | 2.07x faster |
| permission accept latency | 205.9 ns | 115.4 ns | 100.7 ns | 2.04x faster |
| question accept latency | 199.2 ns | 130.4 ns | 104.6 ns | 1.90x faster |
| permission track allocation traffic | 170.79 B/op | 69.78 B/op | 48 B/op | 3.56x lower |
| question track allocation traffic | 155.79 B/op | 51.78 B/op | 32 B/op | 4.87x lower |
| permission/question accept allocation traffic | about 20 B/op | about 20 B/op | 0 B/op | eliminated |

The shared `Arc<str>` request-ID key adds 1.8-3.0% live bytes to isolated pending entries because each allocation carries shared ownership metadata. That small fixed cost is traded for zero allocation when validating/removing entries and for zero-copy request/resolution clones.

## Resolution cloning

Median-of-three release runs:

| payload shape | shared clone | deep clone | speedup | shared incremental heap | deep incremental heap |
| --- | ---: | ---: | ---: | ---: | ---: |
| one 16-byte answer | 14.4 ns | 87.9 ns | 6.06x | 0 B/clone | 112 B/clone |
| one 80-byte answer | 14.3 ns | 79.7 ns | 5.56x | 0 B/clone | 178 B/clone |
| eight 80-byte answers | 14.3 ns | 814.9 ns | 56.87x | 0 B/clone | 1,205 B/clone |
| eight 1,024-byte answers | 14.3 ns | 3,426.7 ns | 230.27x | 0 B/clone | 8,755 B/clone |

The shared representation keeps the same serialized shape as the prior `String`/`Vec` representation; this is covered by a bincode/JSON compatibility test. The zero-byte rows mean that cloning an existing resolution performs no additional payload heap allocation, not that the original payload is free.

## Transcript application

Question resolutions are applied to a transcript through a request-position index instead of scanning the transcript. The comparison uses the pre-optimization reverse scan with early exit and the same already-shared answer payload for both algorithms, so it isolates lookup cost. Positions cover the worst, middle, and best cases rather than only the most favorable case:

| transcript items | question position | reverse scan | indexed lookup | reverse-to-indexed speedup |
| ---: | --- | ---: | ---: | ---: |
| 100 | start | 68.1 ns | 21.1 ns | 3.23x |
| 100 | middle | 38.6 ns | 21.2 ns | 1.83x |
| 100 | end | 14.0 ns | 21.5 ns | 0.65x |
| 1,000 | start | 733.2 ns | 20.6 ns | 35.56x |
| 1,000 | middle | 605.0 ns | 21.7 ns | 27.84x |
| 1,000 | end | 14.1 ns | 21.7 ns | 0.65x |
| 10,000 | start | 6,247.7 ns | 24.3 ns | 257.41x |
| 10,000 | middle | 6,731.2 ns | 22.0 ns | 306.17x |
| 10,000 | end | 13.5 ns | 21.8 ns | 0.62x |
| 50,000 | start | 158,184.8 ns | 25.1 ns | 6,295.91x |
| 50,000 | middle | 28,743.4 ns | 23.9 ns | 1,200.64x |
| 50,000 | end | 13.3 ns | 23.5 ns | 0.57x |

For the common case where the active question is still the final transcript item, the old reverse scan is already slightly faster because it finds the prompt immediately; the index costs about 8-10 ns more. The index is still useful because it makes resolution bounded at roughly 20-25 ns even when an unanswered prompt is buried under tens of thousands of later items. This avoids claiming a user-visible improvement for a case that does not have one.

## Client-visible resolution latency

Median-of-three release runs, with per-run round counts above:

| workload | hash representation 2 clients p50 | current 2 clients p50 | hash representation 8 clients p50 | current 8 clients p50 |
| --- | ---: | ---: | ---: | ---: |
| permission race | 65.22 µs | 66.01 µs | 88.83 µs | 89.52 µs |
| question race | 70.81 µs | 68.20 µs | 103.70 µs | 101.34 µs |

Across the three current runs, two-client p50 stayed within 65.76-72.43 µs and eight-client p50 stayed within 86.97-103.35 µs. p95 values ranged from 111.65-323.70 µs because this in-process multi-threaded loopback benchmark includes Tokio scheduling tail latency; remote-network deployments will be dominated by the network rather than this floor. These end-to-end differences should be treated as noise-level rather than as evidence that resolver nanoseconds dominate user-visible latency.

Every benchmark round also verifies that exactly one response reaches the engine and that all clients receive the same winning resolution. Raw daemon output is in `request-resolution-rounds.txt`; raw transcript output is in `request-resolution-transcript.json`.

## Restart resilience

Pending request state is rebuilt by replaying the persistent daemon journal when a remote engine restarts. A restarted daemon can therefore still validate and arbitrate a response to a question that was requested before the restart. This is best-effort for prompts still present in the bounded journal window rather than a second unbounded state journal. It is covered by both an in-memory journal replay test and a loopback daemon restart test.

Event appends are ordered by a daemon-wide sequencer lock before entering the journal, so client-generated resolution events cannot overtake concurrently produced engine events or make the sequence-indexed journal unsorted.

## Remaining bottleneck

The resolver itself now costs roughly 0.1 µs per operation and accept operations perform no payload allocation, while client-visible loopback resolution is roughly 60-100 µs. The remaining latency is almost entirely asynchronous command ingress, event journaling, TCP fan-out, and task scheduling—not the arbitration data structure. Further reducing resolver nanoseconds would be benchmark overfitting without user-visible benefit. A meaningful next optimization would batch or coalesce outbound daemon frames across clients, but that should be benchmarked against a multi-machine deployment rather than only loopback.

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

Question resolutions are applied to a transcript through a request-position index instead of scanning the transcript. The comparison uses the same already-shared answer payload for every algorithm, so it isolates lookup cost. `forward scan` is the pre-optimization production algorithm, which scanned the whole transcript without an early exit. `reverse early exit` is the best simpler alternative rather than the old production behavior; it is included so the favorable end position is not hidden. Positions cover worst, middle, and best cases:

| transcript items | question position | forward scan | reverse early exit | indexed lookup | forward/indexed | reverse/indexed |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 100 | start | 55.5 ns | 40.5 ns | 17.4 ns | 3.18x | 2.32x |
| 100 | middle | 55.5 ns | 19.7 ns | 17.0 ns | 3.26x | 1.16x |
| 100 | end | 52.6 ns | 11.0 ns | 17.0 ns | 3.09x | 0.65x |
| 1,000 | start | 374.7 ns | 350.1 ns | 17.3 ns | 21.65x | 20.23x |
| 1,000 | middle | 453.1 ns | 144.6 ns | 19.0 ns | 23.81x | 7.60x |
| 1,000 | end | 528.8 ns | 10.8 ns | 17.0 ns | 31.10x | 0.63x |
| 10,000 | start | 3,975.4 ns | 3,359.3 ns | 17.2 ns | 230.77x | 195.00x |
| 10,000 | middle | 4,534.5 ns | 1,623.4 ns | 17.1 ns | 265.52x | 95.06x |
| 10,000 | end | 4,982.1 ns | 10.8 ns | 17.1 ns | 291.24x | 0.63x |
| 50,000 | start | 112,587.9 ns | 144,464.3 ns | 18.1 ns | 6,204.04x | 7,960.56x |
| 50,000 | middle | 112,707.6 ns | 20,093.7 ns | 18.4 ns | 6,129.58x | 1,092.79x |
| 50,000 | end | 113,766.6 ns | 11.1 ns | 17.6 ns | 6,455.76x | 0.63x |

The production baseline scans every item even when the prompt is the final transcript item, so the index is 3.09x faster even in that smallest favorable case and 6,455.76x faster at 50,000 items. A simple reverse scan with early exit would be about 6 ns faster than the index when the prompt is still at the end, but remains linear in the distance from the end and costs 144.5 µs in the 50,000-item worst case. The index instead stays bounded at roughly 17-19 ns. This comparison intentionally shows both where indexing helps most and where a simpler scan would already win by a few nanoseconds.

## Client-visible resolution latency

Median-of-three release runs, with per-run round counts above:

| workload | hash representation 2 clients p50 | current 2 clients p50 | hash representation 8 clients p50 | current 8 clients p50 |
| --- | ---: | ---: | ---: | ---: |
| permission race | 65.22 µs | 66.01 µs | 88.83 µs | 89.52 µs |
| question race | 70.81 µs | 68.20 µs | 103.70 µs | 101.34 µs |

Across the three current runs, two-client p50 stayed within 65.76-72.43 µs and eight-client p50 stayed within 86.97-103.35 µs. p95 values ranged from 111.65-323.70 µs because this in-process multi-threaded loopback benchmark includes Tokio scheduling tail latency; remote-network deployments will be dominated by the network rather than this floor. These end-to-end differences should be treated as noise-level rather than as evidence that resolver nanoseconds dominate user-visible latency.

Every benchmark round also verifies that exactly one response reaches the engine and that all clients receive the same winning resolution. Raw daemon output is in `request-resolution-rounds.txt`; raw transcript output is in `request-resolution-transcript.json`.

## Duplicate-suppression follow-up

The follow-up implementation retains a compact resolved-marker entry after the winning response is accepted. The first daemon-emitted resolution is journaled and broadcast; a later duplicate resolution for the same request is dropped before journaling or client fan-out. Resolved markers are bounded by the same request cache and are evicted before unresolved prompts when the cache fills. Backend connectors also validate option IDs and question shape before forwarding a response, so malformed duplicate input does not consume the winning entry.

Median-of-three release runs:

| measurement | median cost | allocation traffic |
| --- | ---: | ---: |
| first permission resolution tracking | 75.3 ns | 0 B/op |
| duplicate permission resolution suppression | 74.5 ns | 0 B/op |
| first question resolution tracking | 71.4 ns | 0 B/op |
| duplicate question resolution suppression | 70.5 ns | 0 B/op |
| retained resolved permission marker | 154.01 B live/entry | — |
| retained resolved question marker | 153.97 B live/entry | — |

The retained marker is a deliberate bounded memory trade-off: roughly 154 B per resolved request until eviction, compared with 202.01 B for a pending permission and 185.97 B for a pending question. In exchange, duplicate events no longer grow the journal or cause every attached client to re-render an already resolved prompt. End-to-end loopback latency remained noise-level unchanged: permission p50 was 61.05 µs with two clients and 94.09 µs with eight clients; question p50 was 67.30 µs with two clients and 92.03 µs with eight clients.

Transcript duplicate application is constant-time because resolved events use the existing request-position index and exact duplicate resolutions no-op before incrementing the UI revision. A differing authoritative resolution still replaces the optimistic local answer so all clients converge on the winning response. The transcript path now performs one indexed lookup in the answer helper rather than a duplicate-detection lookup followed by a second mutation lookup. Across start/middle/end positions and 100-50,000 item transcripts, median production event application stayed within 19.5-20.9 ns even when the harness conservatively reopened the prompt before every iteration; exact duplicate application stayed within 17.3-21.7 ns. The pending-prompt fast path uses compact per-kind open counts. This measurement uses transcripts without an open prompt—the common redraw state—and rotates across four independent transcript instances to reduce loop-hoisting and cache artifacts:

| transcript items | legacy reverse scan | open-count fast path | speedup |
| ---: | ---: | ---: | ---: |
| 100 | 80.5 ns | 1.63 ns | 48.5x |
| 1,000 | 932.6 ns | 1.62 ns | 573.5x |
| 10,000 | 34,902.0 ns | 1.69 ns | 20,562.4x |
| 50,000 | 201,418.6 ns | 2.10 ns | 95,913.6x |

These are operation-level UX costs, not a claim that the whole interface is literally 95,000x better. They mean a no-op duplicate or redraw with no open prompt no longer scans tens of thousands of transcript items; the fast path is effectively constant-time. Raw follow-up daemon output is in `request-resolution-dedupe-rounds.txt`; raw and median transcript output is in `request-resolution-transcript-followup.json`.

## Restart resilience

Pending request state is rebuilt by replaying the persistent daemon journal when a remote engine restarts. A restarted daemon can therefore still validate and arbitrate a response to a question that was requested before the restart. Permission/question requests and resolutions are also retained in a bounded per-session critical archive when high-volume output evicts them from the ordinary journal window. Turn termination, provider errors, and session lifecycle removal prune that archive. It is capped at 8,192 critical events or 4 MiB of compressed event bytes; one compressed snapshot frame, also capped at 4 MiB, is retained as an ordered replay base. This remains bounded rather than a second unbounded state journal. A later full snapshot still resets the journal, but unresolved pre-restart permission/question prompts are re-journaled once after that snapshot when their sessions are present in the rediscovered state, so reconnecting clients can still see and resolve them. It is covered by in-memory eviction/replay tests, persistent-compaction reload coverage, hub replay ordering coverage, replacement-snapshot recovery coverage, and a loopback daemon restart test.

Permission/question requests and resolutions, turn termination, provider errors, and session lifecycle events now flush their journal entries immediately instead of waiting for the 64 KiB batch used by high-volume output. This is process-crash recovery, not machine-crash fsync durability: entries still do not call `sync_all` on every prompt. Unix journal flushes use positioned writes to avoid a redundant seek. In the median-of-three release append benchmark (`request-resolution-journal-flush.json`), forcing that flush for a 96 B compressed frame raised mean append cost from 83.0 ns to 872.7 ns per event—10.4x for the journal operation, but only about 0.8 µs of added latency for a low-frequency arbitration lifecycle event. High-volume transcript output remains batched.

Post-flush end-to-end loopback medians remained in the existing scheduling-dominated range: permission resolution p50 was 58.41 µs with two clients and 85.44 µs with eight clients; question resolution p50 was 65.46 µs with two clients and 96.00 µs with eight clients. Resolver operations stayed at 72-102 ns with zero allocation traffic for accept/duplicate-resolution operations. These runs are in `request-resolution-durability-rounds.txt`; they measure the integrated journal-flushing path rather than a comparison with flushing disabled.

The retention benchmark uses one compressed snapshot, one compressed question request, and enough independently encoded compressed transcript frames to fill all 4,096 ordinary journal slots. In the median-of-three release run (`request-resolution-journal-retention.json`), the ordinary window evicted both original events while the retained view still contained all 4,098 events in order. Retention cost 138 compressed bytes for the question plus 69 compressed bytes for the replay-base snapshot; merging that bounded retained view cost a median of 114 µs. Recovery reconstruction uses the bounded critical-event archive instead of decoding ordinary transcript frames in the common non-overflowed case: rebuilding the resolver cost a median of 9 µs and extracting the surviving open prompt frame cost 5 µs. This is a correctness/UX measurement, not a claim that adding the archive makes replay faster: ordinary delta replay remained one 94 B event at 4 µs. Version 4 journal records extend the version 3 archive-membership header with a compact critical-class tag, so startup can rebuild eviction and arbitration state without decoding ordinary transcript frames. Version 2 and 3 journals remain readable and are migrated to version 4 on compaction; version 2 classification is parallelized and batch-bounded. In the same benchmark process, loading 4,096 persistent frames cost a median of 1.15 ms with version 4 versus 22.41 ms through the version 3 compatibility path (median per-run speedup 19.52x). Allocation traffic fell from 91,930,507 B to 1,171,441 B, a 78.48x reduction. Those are `stats_alloc` requested allocation bytes, not RSS; they include compressed-frame allocations, ordered-window entries, and reader buffers. The important result is that both reconnecting and already-attached clients can see the still-open prompt after transcript flooding without unbounded journal memory or an additional scan over the whole transcript journal.

Event appends are ordered by a daemon-wide sequencer lock before entering the journal, so client-generated resolution events cannot overtake concurrently produced engine events or make the sequence-indexed journal unsorted.

## Remaining bottleneck

The resolver itself now costs roughly 0.1 µs per operation and accept operations perform no payload allocation, while client-visible loopback resolution is roughly 60-100 µs. The remaining resolution latency is almost entirely asynchronous command ingress, TCP fan-out, and task scheduling—not the arbitration data structure. Outbound frames are already compressed, coalesced per connection, and written with vectored I/O; journaling is batched except for low-frequency lifecycle events. Restart recovery no longer scans or classifies the full transcript journal in the common path. The remaining persistent-load cost is copying compressed frames into per-event allocations and rebuilding the ordered in-memory window (1.15 ms median for this 4,096-frame synthetic journal); real replay still decompresses the events a client actually needs. A lazy disk-backed or shared backing-store frame representation could reduce that cost further, but it would add read amplification and much more lifecycle complexity. Further reducing resolver or transcript nanoseconds would be benchmark overfitting without user-visible benefit. A meaningful next measurement should use real multi-machine, disk-journaled deployments rather than only loopback.

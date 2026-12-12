# Shared turn-queue benchmarks

Date: 2026-12-12  
Branch: `shared-turn-queue`  
Commands:

```
cargo run -q -p hl-engine --release --example turn_queue_bench -- 4 32 128 3
cargo run -q -p hl-engine --release --example turn_queue_bench -- 4 256 128 3
```

Raw output is in `turn-queue-rounds.txt`.

## Method

The benchmark exercises the production wire representation and a real loopback remote-engine daemon with four framed clients:

1. **Payload memory:** compact shared `TurnQueueEntry` values are compared with a naive design that mirrors complete prompts, including attachment bytes, to every client. Serialized bytes use bincode, the same serialization family as the remote protocol. Live bytes are requested allocation bytes measured with `stats_alloc`; they are not RSS.
2. **Clone memory:** shared `Arc<str>` queue text is compared with owned `String` queue text when the same queue is replicated for eight consumers.
3. **Fan-out latency and traffic:** each round applies 128 queue mutations. The reorder workload is mostly move operations with occasional insertion/removal. The churn workload is a stress case that inserts and removes entries continuously. Burst mode submits mutations back-to-back; paced mode spaces them by 1 ms so batching usually cannot help. Final propagation latency starts immediately before the final mutation is written and ends when all four clients observe the final queue state.
4. **Reconnect cost:** after three rounds (384 mutations), a late client connects and the benchmark counts queue frames needed to reach the final state.
5. **Naive comparisons:** live traffic is compared with sending one uncoalesced full queue state per mutation. Reconnect traffic is compared with replaying every one of those full states.

Byte measurements are uncompressed serialized event payloads, not exact compressed transport frames. There is no meaningful pre-feature end-to-end latency baseline: queued prompts were previously stored in provider/client-local queues and were not propagated to other attached clients at all.

## Results

Each remote row is the median of three internal rounds from the recorded run. Redundant rows repeated by both queue sizes are shown once.

### Payload and clone memory

| measurement | workload | compact/shared | naive comparison | reduction |
| --- | --- | ---: | ---: | ---: |
| serialized bytes | 1 prompt, no attachment | 103 B | 103 B | 1.0x |
| live allocation bytes | 1 prompt, no attachment | 120 B | 172 B | 1.4x |
| serialized bytes | 1 prompt, 64 KiB image | 103 B | 65,668 B | 637.6x |
| live allocation bytes | 1 prompt, 64 KiB image | 120 B | 65,789 B | 548.2x |
| serialized bytes | 32 prompts, 1 KiB attachment each | 3,070 B | 36,766 B | 12.0x |
| live allocation bytes | 32 prompts, 1 KiB attachment each | 3,840 B | 40,864 B | 10.6x |
| serialized bytes | 256 prompts, 1 KiB attachment each | 24,730 B | 294,298 B | 11.9x |
| live allocation bytes | 256 prompts, 1 KiB attachment each | 30,720 B | 326,912 B | 10.6x |
| clone allocation bytes | 32 entries × 8 copies | 14,784 B | 27,760 B | 1.9x |
| clone allocation bytes | 256 entries × 8 copies | 116,928 B | 222,544 B | 1.9x |

### Live propagation and reconnect traffic

| queue | workload | p50 final propagation | events/client | event bytes/round | event-byte reduction | reconnect frames | reconnect-byte reduction |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 32 | burst reorder | 0.150 ms | 9.0 | 5,973 B | 70.1x | 2 | 343.8x |
| 32 | paced reorder | 2.419 ms | 128.0 | 10,257 B | 42.8x | 1 | 377.9x |
| 32 | burst churn | 0.167 ms | 13.0 | 11,270 B | 23.4x | 2 | 231.8x |
| 32 | paced churn | 2.426 ms | 128.0 | 17,938 B | 14.7x | 1 | 354.7x |
| 256 | burst reorder | 0.249 ms | 9.0 | 5,954 B | 535.2x | 1 | 394.4x |
| 256 | paced reorder | 2.385 ms | 128.0 | 10,257 B | 307.9x | 1 | 394.4x |
| 256 | burst churn | 0.389 ms | 11.0 | 13,726 B | 173.3x | 1 | 449.3x |
| 256 | paced churn | 2.409 ms | 128.0 | 17,938 B | 132.6x | 1 | 449.3x |

## Interpretation

The largest memory win comes from broadcasting queue metadata rather than copying prompt attachments to every attached client. That is a representation-level improvement, not a fixture-specific optimization; however, it only applies when prompts actually carry attachments. The no-attachment rows intentionally show near parity.

Incremental add/remove/move events avoid reserializing unchanged queue entries. The daemon coalesces bursts and adaptively converts a large incremental batch to a full state only when the full representation plus any required removal-settlement frame is smaller. Reconnect replay compacts to current state instead of replaying obsolete queue states and aggregates direct-dispatch settlement removals into one acknowledgement frame and deduplicates their ids. This is why reorder-heavy traffic and large queues exceed 100x serialized-event-byte reduction in the recorded runs.

The limits are also measured rather than hidden. Paced interactive edits cannot normally be coalesced, so frame count remains 1.0x even though incremental operations still reduce bytes. The 32-entry churn stress case reaches 23.4x live event-byte reduction and 231.8x reconnect-byte reduction. Live small-queue churn remains the weakest burst case because settlement removal ids must be preserved so originating clients can release optimistic payload state. Burst coalescing is scheduler-sensitive, so burst event counts and bytes vary more than the paced rows. Those lower results are correctness and timing costs, not benchmark noise to optimize away.

Loopback final-state propagation stayed sub-millisecond for bursts and below 3 ms for paced edits in this run. These timings are scheduler-sensitive and should not be treated as wide-area network predictions.

## UX changes exercised by the implementation

The shared queue is host-authoritative and visible on every attached client. Clients optimistically show their own submissions as `shared · sending` until the host acknowledges them, while shell and client-only slash work remains marked `this client`. Operators can inspect ordering and kind with `/queue`, reorder shared entries with `/queue-move`, remove entries with `/queue-remove`, restore the newest prompt for editing, or atomically steer the oldest queued item into the active turn.

Known UX trade-offs are explicit rather than hidden by the benchmark: shell/slash follow-ups remain client-local and cannot be reordered across host-shared entries; cancellation restoration for non-prompt compact/review work is still limited; and clients that did not originate a prompt can restore its text but not its attachments after cancellation because attachments are deliberately not broadcast.

## Remaining bottlenecks and next iteration

The main remaining costs are paced-edit frame count and removal-settlement ids. Real network fan-out may also behave differently because these byte measurements ignore compression and loopback hides round-trip effects. The next useful measurement is therefore multi-machine fan-out under controlled latency and packet loss, not further tuning of this loopback fixture.

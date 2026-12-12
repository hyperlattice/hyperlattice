# Shared turn-queue benchmarks

Date: 2026-12-12  
Branch: `shared-turn-queue`  
Command: `cargo run -q --release -p hl-engine --example turn_queue_bench 4 32 128 5` (three runs)

## Method

The benchmark exercises the production wire representation and a real loopback remote-engine daemon with four framed clients:

1. **Payload memory:** compact shared `TurnQueueEntry` values are compared with a naive design that mirrors the complete prompt, including attachment bytes, to every client. Serialized bytes use the same bincode representation family as the remote protocol. Live bytes are requested allocation bytes measured with `stats_alloc`; they are not RSS.
2. **Fan-out latency and event count:** each round applies 128 queue mutations to a 32-entry queue. The burst workload submits them back-to-back, as happens during automated reordering or rapid multi-client edits. The paced workload spaces submissions by 1 ms as a conservative interactive worst case. Final propagation latency starts after the final mutation is written and ends when all four clients observe the final queue state.
3. **Reconnect cost:** after five rounds (640 mutations), a late client reconnects and the benchmark counts queue frames needed to reach the final state.

There is no meaningful pre-feature end-to-end latency baseline: queued prompts were previously stored inside provider/client-local queues and were not propagated to other attached clients at all. The comparisons therefore use explicit naive designs (full-payload mirrors and uncoalesced full-state frames), while also reporting the no-attachment and paced cases where the optimized representation does not reduce traffic.

## Results

Median across the three recorded runs; raw output is in `turn-queue-rounds.txt`.

| measurement | workload | compact/shared | naive comparison | reduction |
| --- | --- | ---: | ---: | ---: |
| serialized bytes | 1 prompt, no attachment | 103 B | 103 B | 1.0x |
| live allocation bytes | 1 prompt, no attachment | 156 B | 172 B | 1.1x |
| serialized bytes | 1 prompt, 64 KiB image | 103 B | 65,668 B | 637.6x |
| live allocation bytes | 1 prompt, 64 KiB image | 156 B | 65,765 B | 421.6x |
| serialized bytes | 32 prompts, 1 KiB attachment each | 3,070 B | 36,766 B | 12.0x |
| live allocation bytes | 32 prompts, 1 KiB attachment each | 4,992 B | 40,096 B | 8.0x |
| serialized bytes | 256 prompts, 1 KiB attachment each | 24,730 B | 294,298 B | 11.9x |
| live allocation bytes | 256 prompts, 1 KiB attachment each | 39,936 B | 320,768 B | 8.0x |
| live queue frames/client | burst, 128 mutations | 1 | 128 | 128.0x |
| live queue frames/client | paced, 128 mutations | 128 | 128 | 1.0x |
| reconnect queue frames | 640 mutations | 1 | 640 | 640.0x |

Final-state propagation remained sub-millisecond on loopback in both workloads:

| workload | run 1 p50 | run 2 p50 | run 3 p50 |
| --- | ---: | ---: | ---: |
| burst | 0.287 ms | 0.280 ms | 0.341 ms |
| paced | 0.627 ms | 0.577 ms | 0.606 ms |

## Interpretation

The largest memory win comes from broadcasting queue metadata rather than copying prompt attachments to every attached client. That is a representation-level improvement, not a fixture-specific optimization; however, it only applies when prompts actually carry attachments. The no-attachment rows are intentionally included and show near parity.

Queue frames are full-state synchronization events, so replacing them with the newest frame is semantically safe. Burst editing therefore collapses to one live frame per client in this run, while reconnect replay is compacted to the latest frame even when the daemon could not coalesce every mutation at ingest time. The paced rows are also intentionally included: interactive edits spaced far enough apart still propagate every mutation, because each intermediate state may be user-visible. The improvement is not claimed for that traffic shape.

## Remaining bottlenecks and next iteration

The remaining cost is full-queue serialization for large queues: every mutation carries all visible entry metadata even though attachments are not duplicated. Incremental add/remove/move operations could reduce that further, but they add ordering and recovery complexity and are not justified by the measured sub-millisecond loopback latency. A better next optimization target is multi-machine fan-out under real network delay, where frame count and payload size interact with TCP behavior differently than in this loopback benchmark.

Known UX trade-offs are explicit rather than hidden by the benchmark: shell/slash follow-ups remain client-local and cannot be reordered across host-shared entries, and clients that did not originate a prompt can restore its text but not its attachments after cancellation because attachments are deliberately not broadcast.

# Shared turn-queue benchmarks

Date: 2026-12-12  
Commands:

```
for _ in 1 2 3 4 5; do
  cargo run -q -p hl-engine --release --example turn_queue_bench -- 4 32 128 3
  cargo run -q -p hl-engine --release --example turn_queue_bench -- 4 256 128 3
done
```

Raw output is in `turn-queue-rounds.txt`.

## Method

The benchmark exercises the production wire representation and a real loopback remote-engine daemon with four framed clients:

1. **Payload memory:** compact shared `TurnQueueEntry` values are compared with a naive design that mirrors complete prompts, including attachment bytes, to every client. Serialized bytes use bincode, the same serialization family as the remote protocol, and include the small attachment-revision metadata cost in compact entries. Live bytes are requested allocation bytes measured with `stats_alloc`; they are not RSS. Edit-uplink bytes compare a text-only in-place edit command that preserves attachments with the same command needlessly carrying one replacement-sized image attachment. Splice-uplink bytes compare a full attachment-list replacement with the atomic positional splice command carrying only inserted attachment bytes; removal splices carry no attachment bytes.
2. **Clone memory:** shared `Arc<str>` queue text is compared with owned `String` queue text when the same queue is replicated for eight consumers.
3. **Fan-out latency and traffic:** each round applies 128 queue mutations. The reorder workload is mostly move operations with occasional insertion/removal. The churn workload is a stress case that inserts and removes entries continuously. The edit workload repeatedly rewrites existing entries in place, matching the shared queued-prompt edit path. Burst mode submits mutations back-to-back; paced mode spaces them by 1 ms so batching usually cannot help. Final propagation latency starts immediately before the final mutation is written and ends when all four clients observe the final queue state.
4. **Reconnect cost:** after three rounds (384 mutations), a late client connects and the benchmark counts queue frames needed to reach the final state.
5. **Naive comparisons:** live traffic is compared with sending one uncoalesced full queue state per mutation. Reconnect traffic is compared with replaying every one of those full states.

The benchmark reports two byte measurements. **Serialized bytes** are uncompressed bincode event payloads and approximate in-memory representation cost. **Wire bytes** are exact server-to-client TCP bytes measured with a byte-counting loopback proxy and divided by the number of clients; they include frame headers, compression, and opportunistic multi-event transport frames. The proxy adds a small copy cost, so propagation timings are conservative loopback measurements. The naive wire baseline cannot run against the production server because that design does not exist there, so it is still modeled as one independently compressed full-state frame per mutation. There is no meaningful pre-feature end-to-end latency baseline: queued prompts were previously stored in provider/client-local queues and were not propagated to other attached clients at all.

## Results

Each remote row is the median of five recorded process repetitions; each repetition first reports the median of three internal rounds. Redundant rows repeated by both queue sizes are shown once.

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

### Edit-command uplink

| attachment payload | attachment-preserving text edit | attachment-resending edit | reduction |
| ---: | ---: | ---: | ---: |
| 1 KiB | 117 B | 1,178 B | 10.1x |
| 64 KiB | 117 B | 65,690 B | 561.5x |

Unchanged edits are eliminated before transmission entirely; the nonzero rows above are real text edits that merely preserve the existing attachment.

### Attachment-splice uplink

These rows include the same accompanying text edit in both commands. The reduction depends on how much of the final attachment list is newly inserted or removed, so the mixed sizes are reported rather than cherry-picking only tiny edits.

| operation | unchanged payload | changed payload | full replacement edit | positional splice edit | reduction |
| --- | ---: | ---: | ---: | ---: | ---: |
| append | 1 KiB | 1 KiB | 2,231 B | 1,194 B | 1.9x |
| append | 64 KiB | 1 KiB | 66,743 B | 1,194 B | 55.9x |
| append | 64 KiB | 64 KiB | 131,255 B | 65,706 B | 2.0x |
| remove suffix | 1 KiB kept | 64 KiB removed | 1,178 B | 141 B | 8.4x |
| remove suffix | 64 KiB kept | 1 KiB removed | 65,690 B | 141 B | 465.9x |

### Live propagation and reconnect traffic

| queue | workload | p50 final propagation | events/client | serialized B/round | serialized reduction | wire B/round | wire reduction | reconnect frames | reconnect wire reduction |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 32 | burst reorder | 0.186 ms | 63.0 | 7,917 B | 54.9x | 4,337 B | 18.5x | 1 | 281.4x |
| 32 | paced reorder | 2.424 ms | 128.0 | 10,257 B | 42.8x | 12,305 B | 6.5x | 1 | 282.1x |
| 32 | burst churn | 0.291 ms | 62.0 | 15,706 B | 17.0x | 6,386 B | 9.8x | 1 | 276.9x |
| 32 | paced churn | 2.467 ms | 128.0 | 17,938 B | 14.7x | 19,986 B | 3.2x | 1 | 277.8x |
| 32 | burst edit | 0.223 ms | 66.0 | 11,006 B | 24.9x | 5,156 B | 12.0x | 1 | 273.1x |
| 32 | paced edit | 2.444 ms | 128.0 | 13,202 B | 19.9x | 15,250 B | 4.0x | 1 | 273.9x |
| 256 | burst reorder | 0.255 ms | 109.0 | 9,573 B | 325.0x | 10,215 B | 16.3x | 1 | 281.0x |
| 256 | paced reorder | 2.545 ms | 128.0 | 10,257 B | 307.9x | 12,305 B | 13.1x | 1 | 281.0x |
| 256 | burst churn | 0.338 ms | 109.0 | 17,459 B | 135.0x | 13,064 B | 11.2x | 1 | 294.1x |
| 256 | paced churn | 2.370 ms | 128.0 | 17,938 B | 132.6x | 19,986 B | 7.3x | 1 | 294.1x |
| 256 | burst edit | 0.271 ms | 120.0 | 13,047 B | 205.2x | 13,036 B | 9.1x | 1 | 303.4x |
| 256 | paced edit | 2.498 ms | 128.0 | 13,202 B | 199.1x | 15,250 B | 7.7x | 1 | 303.2x |

## Interpretation

The largest memory win comes from broadcasting queue metadata rather than copying prompt attachments to every attached client. That is a representation-level improvement, not a fixture-specific optimization; however, it only applies when prompts actually carry attachments. The no-attachment rows intentionally show near parity.

Incremental add/remove/move events avoid reserializing unchanged queue entries. In-place edits reuse the same `Enqueued` upsert representation, so an edit also avoids remove-and-requeue churn and preserves queue position; unchanged edits are normally eliminated before transmission, and the host suppresses redundant broadcasts if one still arrives. The daemon coalesces bursts and adaptively converts a large incremental batch to a full state only when the compressed wire representation of that full state plus any required removal-settlement frame is smaller. Protocol 13 opportunistically combines small event frames that are already queued for the same socket into one compressed multi-event frame, without adding a batching delay; isolated frames bypass the re-encoding path. Protocol 15 added the edit command; protocol 17 added the atomic attachment-splice edit command; protocol 18 adds a small attachment revision so clients can reject stale cached attachment bytes without changing that transport strategy. Reconnect replay compacts to current state instead of replaying obsolete queue states and aggregates direct-dispatch settlement removals into one acknowledgement frame with deduplicated ids. This is why reorder-heavy traffic and large queues exceed 100x serialized-event-byte reduction in the recorded runs; the 256-entry edit rows reach 199.1x to 205.2x, while reconnect replay exceeds 250x even after transport compression. Originating clients also retain only attachment and shortcut state beside the shared `Arc<str>` entry text rather than a second full copy of the prompt text, so text-dominated queued prompts avoid a persistent duplicate allocation on that client.

The compressed-wire live reductions are much lower, 3.2x to 18.5x, and are reported rather than hidden. The naive repetitive full-state baseline compresses efficiently, while each small incremental frame still carries fixed session UUID, queue-entry UUID, sequence, enum, length, and frame-header overhead. Opportunistic transport batching improves small-queue bursts, but it deliberately does not wait for more events, so paced traffic is unchanged and burst results remain scheduler-sensitive. Replaying compacted state remains 273.1x to 303.2x cheaper on the wire because it avoids hundreds of frames entirely. Chasing a uniform 100x live-wire ratio would require removing ordering/identity information or delaying user-visible mutations merely to win this fixture, so that would be overfitting rather than a correctness-preserving optimization.

The other limits are also measured. Paced interactive edits cannot normally be coalesced, so frame count remains 1.0x even though incremental operations still reduce bytes. Live small-queue churn is the weakest case because settlement removal ids must be preserved so originating clients can release optimistic payload state. Burst coalescing is scheduler-sensitive, so burst event counts and bytes vary more than the paced rows. Those lower results are correctness and timing costs, not benchmark noise to optimize away.

Loopback final-state propagation stayed sub-millisecond for bursts and below 3 ms for paced edits in this run. These timings are scheduler-sensitive and should not be treated as wide-area network predictions.

## UX changes exercised by the implementation

The shared queue is host-authoritative and visible on every attached client. Clients optimistically show their own submissions as `you · sending` until the host acknowledges them, then keep them marked `you`; shell and client-only slash work remains marked `this client`. Operators can inspect, search, and act on ordering and kind with `/queue`, `Alt+Q`, or the clickable queued-count indicator in the composer footer; the picker now offers edit, send/steer-now, move up/down/front/end, remove, and copy actions for the selected entry. Numeric `/queue-move`, `/queue-remove`, and `/queue-edit` commands remain available, with editing defaulting to the newest prompt. Shared prompt edits happen in place: the entry keeps its id and position, the footer shows `editing queue`, Ctrl+C cancels the edit without cancelling the running turn, and a concurrent edit elsewhere raises a persistent `editing conflict` indicator while the picker exposes the newer text. Text-only edits preserve attachments without retransmitting their bytes (117 B versus 65,690 B serialized for a 64 KiB image), unchanged edits send no host command, originating clients can replace attachments, and attachment additions, removals, and replacements use one atomic positional splice command. Clients send only inserted attachment bytes; suffix removal of a 1 KiB attachment from behind a 64 KiB image is 465.9x smaller than replacing the whole list. Non-originating clients can append attachments even when the original attachment bytes are hidden; those hidden bytes are preserved rather than copied. If attachment state changed elsewhere and the client no longer knows the full list, safe end-appends still work while unsafe reordering or removal is rejected rather than silently dropping hidden bytes. Attachment revisions also detect same-count replacements: stale cached bytes are dropped as soon as authoritative queue state advances, so a later edit cannot silently reapply an obsolete attachment list.

Known UX trade-offs are explicit rather than hidden by the benchmark: shell/slash follow-ups remain client-local and cannot be reordered across host-shared entries; cancellation restoration for non-prompt compact/review work is still limited; and clients that did not originate a prompt can edit its text while preserving hidden attachments, but still cannot remove, reorder, or restore those hidden attachments because attachments are deliberately not broadcast.

## Remaining bottlenecks and next iteration

The main remaining costs are paced-edit frame count, removal-settlement ids, and fixed per-frame identity overhead. Compression cannot remove those small-frame costs, and the repetitive fixture compresses the naive baseline unusually well, so the live-wire ratios here are conservative rather than a target for further tuning. Real network fan-out may also behave differently because loopback hides round-trip and bandwidth effects. The next useful measurement is therefore multi-machine fan-out under controlled latency, bandwidth, and packet loss, not further tuning of this loopback fixture.

# Placement capacity probe benchmark

## Scope

This benchmark measures the placement probe handshake added for distributed scheduling. It separates two effects:

- session-summary serialization and handshake payload size, using a synthetic in-memory daemon hub;
- loopback round-trip latency, comparing the previous persistent probe handshake with the one-shot probe path;
- allocation traffic and latency for generating the bounded session-summary vector itself.

It does not include WAN latency, SSH process startup, remote account/provider latency, or a production mixed workload. Results therefore show reduced daemon work and payload size, not a universal end-to-end latency multiplier.

Harness commands:

```sh
cargo test -p hl-engine benchmark_placement_probe_payload --lib -- --ignored --nocapture
cargo test -p hl-engine benchmark_capacity_probe_roundtrip --lib -- --ignored --nocapture
```

## Summary serialization and payload size

The payload harness uses varied deterministic session titles and reports both raw bincode frame size and compressed wire size. Raw size avoids over-crediting compression; compressed size is the actual transport representation when compression is beneficial.

| Daemon sessions | Summarized sessions | Summary generation | Full raw | Capacity raw | Raw reduction | Full wire | Capacity wire | Wire reduction |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 0 | 0 | 0.345 us | 194 B | 194 B | 1.0x | 194 B | 194 B | 1.0x |
| 8 | 8 | 7.225 us | 1,650 B | 194 B | 8.5x | 512 B | 194 B | 2.6x |
| 64 | 64 | 73.185 us | 11,842 B | 194 B | 61.0x | 1,334 B | 194 B | 6.9x |
| 256 | 64 | 309.745 us | 11,842 B | 194 B | 61.0x | 1,352 B | 194 B | 7.0x |

The 256-session case summarizes only the 64 most recent non-archived sessions, matching the existing handshake behavior. Capacity probes omit that summary vector entirely; they still return capabilities, load, account quota status, protocol, node identity, latest journal sequence, and a session-summary version.

## Summary generation work

The summary harness also compares the previous clone-the-world implementation with the bounded-selection implementation on the same synthetic hub. Allocation bytes are `stats_alloc` allocation traffic per generated summary, not peak RSS.

| Daemon sessions | Legacy generation | Current generation | Speedup | Legacy allocation traffic | Current allocation traffic | Allocation reduction |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 8 | 12.320 us | 7.225 us | 1.71x | 5,143 B | 1,952 B | 2.6x |
| 64 | 110.440 us | 73.185 us | 1.51x | 44,607 B | 20,224 B | 2.2x |
| 256 | 472.715 us | 309.745 us | 1.53x | 177,279 B | 23,084 B | 7.7x |

The allocation reduction grows when most sessions are not included in the 64-summary bound. These measurements isolate summary generation; capacity probes avoid this work entirely.

## Loopback round trip

The round-trip harness starts an otherwise idle loopback daemon and alternately warms both probe forms before measuring 200 sequential probes of each form. Median results on this machine:

| Probe form | Median round trip |
| --- | ---: |
| Persistent full probe | 333 us |
| One-shot capacity probe | 267 us |

That is a 1.25x loopback latency reduction even with zero daemon sessions. The payload table shows the additional server-side serialization and network reduction when sessions are present. Real deployments will see different ratios because SSH startup and network round trips often dominate these microseconds.

## Interpretation

The primary win is avoiding unnecessary work on busy daemons: at 64 summarized sessions the probe payload is 61.0x smaller before compression and 6.9x smaller on the wire, while summary generation work drops out of the probe path. Background peer watchers use the same lightweight probe and refetch detailed session summaries only when the remote session-summary version changes, rather than cloning and transferring them on every watcher tick. The one-shot handshake also avoids allocating the persistent subscription, replay, frame queue, control channel, and writer task used by full remote clients. At zero sessions there is no payload reduction, so the feature should not be represented as a fixed speedup independent of workload.

# Placement capacity probe benchmark

## Scope

This benchmark measures the placement probe handshake added for distributed scheduling. It separates two effects:

- session-summary serialization and handshake payload size, using a synthetic in-memory daemon hub;
- loopback round-trip latency, comparing the previous persistent probe handshake with the one-shot probe path.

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
| 0 | 0 | 1.905 us | 186 B | 186 B | 1.0x | 186 B | 186 B | 1.0x |
| 8 | 8 | 10.360 us | 1,642 B | 186 B | 8.8x | 502 B | 186 B | 2.7x |
| 64 | 64 | 81.945 us | 11,834 B | 186 B | 63.6x | 1,350 B | 186 B | 7.3x |
| 256 | 64 | 388.825 us | 11,834 B | 186 B | 63.6x | 1,435 B | 186 B | 7.7x |

The 256-session case summarizes only the 64 most recent non-archived sessions, matching the existing handshake behavior. Capacity probes omit that summary vector entirely; they still return capabilities, load, account quota status, protocol, node identity, and latest journal sequence.

## Loopback round trip

The round-trip harness starts an otherwise idle loopback daemon and alternately warms both probe forms before measuring 200 sequential probes of each form. Median results on this machine:

| Probe form | Median round trip |
| --- | ---: |
| Persistent full probe | 330 us |
| One-shot capacity probe | 254 us |

That is a 1.30x loopback latency reduction even with zero daemon sessions. The payload table shows the additional server-side serialization and network reduction when sessions are present. Real deployments will see different ratios because SSH startup and network round trips often dominate these microseconds.

## Interpretation

The primary win is avoiding unnecessary work on busy daemons: at 64 summarized sessions the probe payload is 63.6x smaller before compression and 7.3x smaller on the wire, while summary generation work drops out of the probe path. The one-shot handshake also avoids allocating the persistent subscription, replay, frame queue, control channel, and writer task used by full remote clients. At zero sessions there is no payload reduction, so the feature should not be represented as a fixed speedup independent of workload.

# Fixed mux session viewport: resize benchmark

Pinning gives multiple viewers a stable terminal size. The daemon bypasses PTY
resize, layout traversal and persistence for incoming viewer resizes while pinned.
Follower mode still updates the shared terminal dimensions. These modes do
different work: the table measures the work avoided by pinning, not a transparent
speedup for a resize that still changes the terminal.

## Results

Linux x86-64 (Xeon Platinum 8573C), Rust 1.95.0, release build, two TCP mux
clients, real shell PTYs. Latency is end-to-end request/response, not keystroke
or screen repaint latency. Values are medians of per-round statistics:

| Viewports | Follow p50 / p95 (µs) | Fixed p50 / p95 (µs) | Follow / fixed allocation (bytes/request) |
| --- | ---: | ---: | ---: |
| 1 pane, repeated | 57.58 / 137.75 | 36.88 / 85.07 | 5,073 / 3,405 |
| 1 pane, mixed | 66.97 / 145.88 | 36.81 / 87.13 | 5,072 / 3,406 |
| 8 panes, repeated | 59.20 / 124.06 | 36.59 / 77.94 | 8,387 / 3,405 |
| 8 panes, mixed | 84.52 / 193.66 | 36.55 / 69.59 | 8,386 / 3,406 |
| 24 panes, repeated | 58.64 / 150.08 | 36.88 / 62.56 | 16,568 / 3,405 |
| 24 panes, mixed | 141.76 / 389.31 | 36.80 / 88.94 | 16,606 / 3,406 |
| 11 panes, isolated holdout | 52.59 / 126.39 | 36.80 / 84.82 | 10,038 / 3,414 |

The 24-pane mixed run was 3.85× faster at p50, 4.38× at p95, and did
4.87× less allocation traffic with fixed sizing. The holdout used a new pane
count and a different sequence of drags, repeated sizes and viewer switches. Median Linux
process high-water RSS was 5,476 KiB following vs. 5,352 KiB fixed (2.3% lower).
Ranges overlapped (5,392–5,508 KiB vs. 5,300–5,484 KiB). This is **not** evidence
of a large resident-memory improvement. The allocator counter covers both the
clients and daemon in the test process; it measures traffic, not live memory.

### Iteration on the same PR

The follow-client path now walks borrowed layout IDs and looks up pane handles
under one session read lock, rather than cloning pane IDs and relocking for
each pane. Comparing that path to the first PR commit (`b591a9c`), median
allocation for 24 mixed panes fell from 19,202 to 16,606 bytes/request (13.5%).
Repeated paired runs showed variable latency between revisions, so this
iteration does not claim a measured wall-time improvement for follower mode.

The viewport lock also serializes layout-driven resizes with pinning. The
attach UI repaints when the local terminal grows and waits for the next frame
on a follower shrink before deciding whether the view is too small to accept
input. Nothing changes remote terminal dimensions merely to fit a small viewer
while pinned.

## Reproduce

```sh
cargo build --locked -p hl-mux --release --example session_viewport_bench
target/release/examples/session_viewport_bench
target/release/examples/session_viewport_bench holdout-follow
target/release/examples/session_viewport_bench holdout-fixed
```

The main run uses 24 warmup and 240 measured resize requests per round, seven
alternating mode pairs per pane count and workload. Captured results use two
process repetitions per revision in opposite order, with the same two CPU
affinities. For the holdout, run each mode in a fresh process and alternate
which goes first; the saved holdout is seven such pairs. The benchmark checks
the resulting viewport and (in the second revision) the daemon-reported
pane rows before accepting results. Repeated sizes are duplicate requests,
not real-time pauses. Discarding all resize requests would fail the
follow-client check.

Raw rows: [revision comparison](session-viewport-rounds.csv) and
[isolated holdout with RSS](session-viewport-holdout.csv). Measurements are
local Linux loopback with idle shells; no conclusion is drawn about macOS,
cross-machine latency, or sustained terminal output.

## Next useful experiment

Measure resize request counts during real terminal drags and simultaneous
output; then coalesce pending notifications per client while preserving the
latest dimensions. Compare end-to-end repaint and key latency as well as
allocation, and re-run the pinned and follow-client cases on the combined
daemon/mux branch before enabling the feature there.

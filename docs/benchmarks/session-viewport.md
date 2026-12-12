# Fixed mux session viewport: resize benchmark

Pinning gives multiple viewers a stable terminal size. The daemon bypasses PTY
resize, layout traversal and persistence for incoming viewer resizes while pinned.
Follower mode still updates the shared terminal dimensions. These modes do
different work: the table measures the work avoided by pinning, not a transparent
speedup for a resize that still changes the terminal.

## Results

Linux x86-64 (Xeon Platinum 8573C), Rust 1.95.0, release build, two TCP mux
clients, real shell PTYs. Latency is end-to-end request/response, not keystroke
or screen repaint latency. Values are medians of per-round statistics across
two process repetitions of the branch after integration with current `main`:

| Viewports | Follow p50 / p95 (µs) | Fixed p50 / p95 (µs) | Follow / fixed allocation (bytes/request) |
| --- | ---: | ---: | ---: |
| 1 pane, repeated | 30.58 / 54.61 | 24.73 / 30.80 | 4,152 / 3,322 |
| 1 pane, mixed | 44.03 / 91.00 | 23.43 / 28.54 | 4,266 / 3,322 |
| 8 panes, repeated | 44.64 / 64.36 | 22.13 / 26.22 | 6,321 / 3,321 |
| 8 panes, mixed | 62.44 / 137.80 | 23.50 / 30.58 | 6,215 / 3,322 |
| 24 panes, repeated | 49.09 / 83.89 | 23.76 / 31.53 | 7,809 / 3,323 |
| 24 panes, mixed | 91.23 / 297.35 | 22.62 / 28.42 | 12,016 / 3,322 |
| 11 panes, isolated holdout | 29.04 / 49.55 | 23.76 / 27.94 | 6,617 / 3,330 |

The 24-pane mixed run was 4.03× faster at p50, 10.46× at p95, and did
3.62× less allocation traffic with fixed sizing. The holdout used a new pane
count and a different sequence of drags, repeated sizes and viewer switches. Median Linux
process high-water RSS was 6,876 KiB following vs. 6,812 KiB fixed (0.9% lower).
Ranges overlapped (6,800–6,920 KiB vs. 6,776–6,884 KiB). This is **not** evidence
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
alternating mode pairs per pane count and workload. The original before/after
comparison used two process repetitions per revision in opposite order with the
same two CPU affinities; the integrated-head validation used two unrestricted
process repetitions. For the holdout, run each mode in a fresh process and
alternate which goes first; the saved holdout is seven such pairs. The benchmark
checks the resulting viewport and daemon-reported pane rows before accepting
results. Repeated sizes are duplicate requests, not real-time pauses.
Discarding all resize requests would fail the follow-client check.

Raw rows: [revision comparison](session-viewport-rounds.csv) and
[isolated holdout with RSS](session-viewport-holdout.csv). Measurements are
local Linux loopback with idle shells; no conclusion is drawn about macOS,
cross-machine latency, or sustained terminal output.

## Next useful experiment

Measure resize request counts during real terminal drags and simultaneous
output; then coalesce pending notifications per client while preserving the
latest dimensions. Compare end-to-end repaint and key latency as well as
allocation before changing the resize protocol further.

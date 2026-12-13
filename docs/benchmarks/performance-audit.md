# Hyperlattice performance audit

12 December 2026 · Windows x64 · baseline `969191ef5` · five release runs per side

**The 10,000-key context watch cleared the 100× latency target. No measured workload used 100× less peak process memory.** Median watch time dropped from 16.23 s to 99.86 ms, a 162.5× speedup. The command emitted the same 1,875,961 bytes in order. Peak memory rose slightly from 16.05 to 16.15 MiB. On the 5,000-key watch the speedup was 59.2×. Both results apply to a dense prefix with one event per key.

**Zen rendering delivered the largest measured memory saving.** A first render dropped from 116.76 ms to 7.12 ms, or 16.4× faster. The process peak fell from 44.05 to 15.00 MiB, a 66% reduction. Allocated bytes over the render fell 491×. For the fixture process as a whole, median wall time went from 159.02 to 45.28 ms. The render accounted for about 73% of the original process time, so a 16× render improvement cannot translate into 16× faster startup.

## Release results

Each cell gives the median followed by the full range. The [raw timing and memory samples](performance-runs.csv) contain 190 successful invocations over 19 workloads. All corresponding outputs matched. The first thirteen rows time complete CLI commands. The remaining six measure the named operation within a process. All memory columns cover the whole child process.

| Workload | Before ms | After ms | Before peak MiB | After peak MiB |
| --- | ---: | ---: | ---: | ---: |
| Watch 1,000 | 220.99 (201.98–323.64) | 61.21 (34.61–699.51) | 15.98 (15.97–16.18) | 16.02 (15.91–16.05) |
| Watch 5,000 | 4417.45 (3623.02–4751.14) | 74.58 (60.55–139.19) | 16.01 (15.93–16.10) | 16.25 (16.19–16.30) |
| Watch 10,000 | 16226.68 (15800.04–21664.79) | 99.86 (98.27–169.79) | 16.05 (16.02–16.09) | 16.15 (16.06–16.18) |
| Watch caught up | 123.33 (115.33–685.09) | 45.54 (42.11–88.56) | 15.92 (15.88–16.01) | 15.76 (15.71–15.82) |
| Watch one key | 39.06 (30.45–291.64) | 45.12 (32.88–285.66) | 15.93 (15.82–15.94) | 15.84 (15.80–15.91) |
| Worker status | 325.11 (281.59–400.70) | 325.72 (275.15–394.53) | 15.29 (15.23–15.30) | 15.38 (15.36–15.42) |
| Sessions cold | 344.27 (61.53–974.21) | 77.94 (57.75–127.40) | 15.97 (15.90–16.11) | 16.09 (15.96–16.22) |
| Sessions warm | 45.25 (38.55–49.72) | 43.65 (36.63–76.46) | 15.49 (15.43–15.64) | 15.54 (15.51–15.66) |
| 3 snippets cold | 932.24 (422.19–3090.73) | 653.29 (448.73–893.47) | 23.20 (20.19–28.36) | 19.86 (19.29–20.53) |
| 3 snippets warm | 76.45 (61.78–453.64) | 52.45 (43.97–80.77) | 26.38 (23.30–34.00) | 17.78 (17.59–17.92) |
| Search miss | 88.80 (77.43–403.01) | 78.87 (61.23–110.44) | 16.69 (16.47–16.81) | 16.74 (16.59–16.86) |
| Export cold | 1228.57 (593.75–3090.24) | 882.66 (477.99–2321.61) | 18.22 (17.77–18.61) | 18.36 (17.93–18.60) |
| Export warm | 257.18 (135.38–838.77) | 215.06 (116.29–1700.23) | 16.05 (16.04–16.10) | 15.99 (15.95–16.02) |
| 32 MiB log scan | 27.42 (26.63–162.42) | 14.46 (13.33–40.26) | 8.42 (8.41–8.44) | 8.41 (8.41–8.42) |
| Text capture | 0.278 (0.269–0.360) | 0.191 (0.148–0.340) | 8.48 (8.47–8.49) | 8.45 (8.45–8.45) |
| Partial resync | 6.30 (5.74–7.94) | 7.01 (4.51–7.89) | 12.64 (12.62–12.66) | 12.66 (12.64–12.68) |
| Markdown render | 39.68 (33.93–67.35) | 26.58 (19.80–36.18) | 14.93 (14.89–14.98) | 14.97 (14.95–15.01) |
| Zen render | 116.76 (109.75–162.68) | 7.12 (4.31–7.67) | 44.05 (43.26–45.95) | 15.00 (14.82–15.04) |
| Sidebar frame | 1.41 (1.34–1.98) | 1.47 (0.91–1.69) | 14.77 (14.75–14.95) | 15.04 (14.79–15.05) |

### What the measurements support

* **Dense watch.** At 10,000 keys median child CPU fell from 14.86 s to 94 ms and process reads from 188.65 MB to 1.41 MB. The original CPU time approaches one full core for the duration of the command. The new path still has to serialize and write 10,000 JSON lines. The 5,000-key case saved 4.34 s with a small increase in median peak memory. The caught-up watch had disjoint timing ranges. The 1,000-key case had a 700 ms outlier after the change, so its latency result is inconclusive.
* **Snippets.** The warm three-result query read 1.31 MB instead of 40.81 MB. Median peak memory fell from 26.38 to 17.78 MiB. Cold search still scans the corpus. Both latency ranges overlap, so no reliable wall-time gain is claimed.
* **Worker.** The log scan accounted for about 8% of the original median status time when compared with the isolated fixture. Median process reads for status fell from 33,556,015 to 21,191 bytes, including runtime I/O. PID checks, process startup and storage still dominate. The full command showed no measurable latency win.
* **Controls and possible regressions.** Sparse watch, partial resync and sidebar median times rose. Their ranges overlap. Individual export and session-listing runs varied widely on both builds. Capture and ordinary Markdown had lower median times and fewer allocations but overlapping time ranges. These noisy results do not establish a latency change in either direction. The shared host was at 14.8% CPU before the run. A dedicated host would give stronger evidence for short operations.

### Allocation traffic

The [instrumented CSV](performance-allocations.csv) contains 50 additional samples. Counts exclude reallocations, which are recorded separately. Byte totals include positive reallocation growth. The ratio divides baseline bytes by changed bytes.

| Operation | Allocations before | Allocations after | Bytes before | Bytes after | Ratio |
| --- | ---: | ---: | ---: | ---: | ---: |
| 32 MiB log scan | 5 | 2 | 16,670 | 106 | 157.26× |
| Text capture | 2,026 | 1 | 255,256 | 126,976 | 2.01× |
| Partial resync | 4,196 | 4,196 | 1,133,554 | 1,133,554 | 1.00× |
| Markdown render | 514,231 | 55,223 | 105,417,789 | 48,269,997 | 2.18× |
| Zen render | 5,377,781 | 992 | 1,155,928,162 | 2,351,902 | 491.49× |

All byte totals above were constant across the five samples apart from the baseline Markdown render, which ranged from 105,417,789 to 105,467,981 bytes. The new capture makes one initial allocation and 12 reallocations. The new log scanner keeps its 4 KiB buffer on the stack. Its small heap count says little about total application memory.

## What changed

| Area | Finding and change | Boundary or tradeoff |
| --- | --- | --- |
| [Context watch](../../crates/engine/src/context/read.rs) | The old reader materialized every matching key, sought each key separately and repeatedly sorted the partial page. The CLI asks for 100 rows at a time, including a final empty fetch on an exact multiple. A 10,000-key watch made 1,010,000 key lookups. An ordered probe of subject 101 now selects per-key seeks for narrow prefixes or a limited sequence scan for broad ones. | A single read snapshot covers the probes and merge. Overlapping prefixes and covered exact keys are removed before counting or merging. An unsigned cursor beyond the SQLite row ID range returns no old events. A prefix with over 100 subjects but very low event density can still force a long scan. |
| [Worker status](../../crates/engine/src/orchestrator/process.rs) | A refresh under the store lock read every new byte in 8 KiB chunks to retain 4 KiB. It now samples the open file length and reads at most 4 KiB from the new region. A known error needs no more payload reads. | The cursor advances by the logical delta. Appends beyond the sample wait for the next poll. A truncation during the read resets the offset for retry. Equal-length log replacement remains undetectable with this cursor. |
| [Session snippets](../../crates/tui/src/main.rs) | Search still considers all candidates. Limiting the ordered matches before loading their histories cuts 96 history requests to three in this fixture. The pending map carries the corresponding titles. | An error limited to loading a snippet outside the requested page no longer aborts that page. Counting and filtering still happen first. |
| [Transcript](../../crates/tui/src/transcript/render.rs) | Zen mode identifies hidden intermediate answers before scheduling Markdown work. Cache eviction clones just the chosen key, instead of every candidate at each eviction. | Changing visibility can defer work until the user reveals a reply. Visible formatting and cache budgets are unchanged. The previous transcript benchmark could render seeded demo history. Both fixtures now remove it before loading input. |
| [Sidebar](../../crates/tui/src/sidebar/mod.rs) and [prompt history](../../crates/tui/src/prompt_history.rs) | Reuse ordered project groups, filter archived projects before collecting their sessions and preserve pinned order. This eliminates repeated linear group searches. Parse prompts newest first and stop at 1,000 distinct entries. | The file still has a 512 KiB read budget. The append handle closes before compaction to allow Windows replacement. |
| [Terminal](../../crates/tui/src/terminal/mod.rs) and [capture](../../crates/mux/src/render.rs) | Iterate borrowed scrollback rows once. Append directly to text and trimmed VT buffers. Index uncompressed rows directly in [vendored vt100](../../vendor/vt100/src/grid.rs). Release the pane lock before compression. | Repeated rows still use run lengths. Tests cover wrapping, Unicode, repeated and blank rows, trimming, zero lines and partial resync. Parser output skips rebuilding inspector task lists because only IDs, labels and exit state are consumed. |
| [Mux client](../../crates/mux/src/client.rs) | A dropped request or a missing acknowledgment could retain a sender. Only awaited replies now register a sender. A guard removes pending state on cancellation, write error or timeout. | A duplex transport test covers unacknowledged input, cancellation and a late rejection followed by a valid acknowledgment. The wire format is unchanged. |
| [Remote engine](../../crates/engine/src/remote.rs) | Borrow ordinary events under the append lock, move the final queue, reuse snapshot classification, sample system memory once and avoid Git probes on account-only updates. | Project updates and snapshots still refresh repository labels. Out-of-band Git remote edits may remain stale until such a refresh. No daemon speedup is inferred from the CLI data. |

## Evidence and limits

Output checks, regression tests and an independent model of the watch results verify that both builds did equivalent work. CPU time, process I/O and a separately instrumented allocator help explain the differences. The [decision trail](performance-decisions.tsv) records discarded experiments and build retries.

* Baseline `969191ef525b9221842817f4b6e64714f58b1e4f` and the local changes use the same lockfile, Windows x64 release profile, thin LTO and one codegen unit. The machine has an Intel Core Ultra 7 155H, 22 logical processors and 32 GB RAM. Tools were Rust 1.95.0 and CPython 3.13.2. The upstream placement change `4858adce1` arrived during the audit and is outside both sides.
* The [driver](../../scripts/bench-audit.py) alternates which side goes first each round. Each invocation uses a fresh child and drains both pipes. Process wall time includes startup. For the five [operation fixtures](../../crates/tui/examples/performance_bench.rs) the reported latency clock starts after fixture setup. The sidebar reports the mean time per upsert and render within a process. Parent-side validation runs outside the clock. The raw CSV also records whole-process wall time, CPU time and read counters. Windows read counters include cached and other process I/O. CPU time is coarse on short runs and excludes child processes.
* Peak memory is the Windows process peak working set, including fixture construction and runtime overhead. It excludes subprocesses and the Python runner. Instrumented tests use `stats_alloc` around the operation in a separate executable. Allocation traffic sums requests over time, including repeatedly reused memory. It cannot establish a live-heap or process-memory reduction of the same magnitude.
* Watch fixtures exercise the actual CLI, SQLite indexes, pagination, serialization and pipe output. Each checks every ordered subject and sequence. An untimed independent model compares 52 ordered results and counts over 1,478 interleaved events, including 99, 100 and 101 distinct subjects, overlapping filters, repeated updates, Unicode and a large unsigned cursor.
* The status command reads a synthetic failed worker record with 32 MiB plus a final error line. Every trial restores the unread cursor and verifies the saved offset and user-visible error. Windows PID checks and durable state updates are included. The isolated scanner only times reading the prepared log.
* The existing CLI generator writes 48 Codex and 48 Claude histories, each with 24 turns and 16 KiB tool payloads. Search and export use eight jobs. Cold means the five derived cache directories were removed and checked. Warm means an immediate repeat. Neither condition flushes the OS file cache. Session output is checked byte for byte by SHA-256. Export checks all 96 files and hashes relative paths and contents.
* Capture checks 2,024 rows including 2,000 retained rows. Resync uses 2,000 input lines, partial replay and a 120 × 40 render. The cold Markdown case has 2,048 paragraphs. Zen hides 24 intermediate replies of 1,024 paragraphs each while retaining the final answers. Screen checks use lengths, xxHash64 and expected visible content. The [sidebar fixture](../../crates/tui/examples/sidebar_bench.rs) checks the final frame after 40 upserts among 10,000 sessions in 1,000 projects. Its size column counts iterations. Other rows report output bytes.

## Validation

**The final Windows workspace run had 1,702 passes, 107 failures and 15 ignored tests.** The [validation record](performance-validation.txt) lists the totals per target, every failed test and the new regression checks. The run completed all 51 targets with exit code 101. The first complete run had 1,697 passes and 112 failures. The later fixes restored four PTY smoke tests and the worktree path test. A release decision still needs a green suite on supported platforms.

| Failure group | Count | Evidence |
| --- | ---: | --- |
| Fixture process launch | 99 | Windows `CreateProcessW` failed for two mux unit tests, 89 mux integration tests and eight TUI library tests. Fixtures invoke Unix program paths or commands such as `sleep` and `python3` not resolved by the PTY backend. |
| Remote shell | 1 | The configured scrollback test timed out awaiting output. |
| Clipboard and node discovery | 2 | The tests depend on Unix executable mocks and PATH assumptions. The SSH mock was bypassed and the test failed resolving the example host. The Tailscale test found no discovered node. |
| Node memory | 1 | A test expects a value where the mux RSS implementation returns `None` outside Linux and macOS. The failed node test left a daemon running. Only verified test daemons under the two scratch paths were stopped. |
| Shell persistence | 4 | The first case entered the TUI but timed out waiting for the shell prompt. The panic poisoned the shared test mutex. Each of the other three cases timed out at the same `HL_SHELL>` prompt in its own process. All four send a CSI-u shortcut before waiting. They do not reach the persistence assertions on this host. |

The baseline had 21 library failures. The 11 remaining library failures were also present in that baseline. There was no full integration baseline, so the other failures cannot all be classified as pre-existing.

* All 80 core and 421 active engine library tests passed. The 37 context CLI tests, 11 sessions tests, 19 JSON execution tests and five active PTY smoke tests passed. New regression coverage includes cursor bounds, Unicode and overlapping prefixes, stderr truncation, multi-match snippet pagination, Zen visibility, cancellation, late acknowledgments and wrapped capture.
* Formatting and whitespace checks passed. The initial Windows Clippy run failed on platform-specific warnings. `cargo clippy --workspace --all-targets -- -D warnings` passed after the fixes and again after the keyboard change.
* The Windows terminal backend rejected optional keyboard protocol flags at startup. The [runtime](../../crates/tui/src/runtime.rs) now ignores only `Unsupported` for that optional command. Other I/O errors propagate and the matching pop is enabled only on success. Additional portability fixes cover rooted folder mentions, native path expectations, a writable test handle for timestamps, local drive-letter Git remotes and closing the prompt-history handle before replacement.
* Local `cargo audit` and a repeat with `--no-fetch --json` scanned 457 locked dependencies. The local database reported zero known vulnerabilities and two maintenance warnings for `bincode 1.3.3` (RUSTSEC-2025-0141) and `chrono 0.4.45` (RUSTSEC-2026-0543). No dependency versions changed. Replacements need compatibility checks for stored data and wire formats.
* Review of the daemon, mux and UI identified a signed cursor conversion and unnecessary work on archived groups. Both were addressed. The final changes have not had an independent review.

### Build history

Earlier Windows builds hit a page-file limit and a locked executable. The first complete test run used two build jobs and a separate output directory. A later cleanup removed scratch executables, compiler artifacts and transient logs during the targeted recheck. The paired CSVs had already been written outside the build tree. The final suite used a fresh temporary target, four build jobs, no test debug symbols and unoptimized tests. Both complete runs used process-local `core.autocrlf=false` with `NO_COLOR` unset. No user configuration was changed.

A fresh build of the final code passed all 52 watch checks again. It matched the saved release hashes and lengths on all 13 CLI workloads. Those debug checks were excluded from timings. An initial pilot exposed an invalid transcript fixture and was discarded. The corrected pilot verified the requested session, watch and export outputs. A smaller watch check was superseded by the 52 comparisons in the driver.

## Remaining work, in priority order

1. **Sustained memory under a slow reader.** The remote engine has a byte-budgeted frame queue alongside unbounded control, event and command channels. Run a sustained slow-consumer replay against a local daemon, recording queue depth, process memory, acknowledgments and resume cursors. A blanket drop policy could lose critical events. These short process measurements cannot establish a long-running memory ceiling. The Windows mux also needs native RSS reporting before node status can expose this metric reliably.
2. **Large searchable histories.** [Interactive history search](../../crates/engine/src/history/search.rs) retains original and normalized text and rehashes the full prior prefix on append to detect rewrites. Measure a large incrementally growing corpus and preserve the middle-of-file rewrite tests before changing that representation. CLI page limiting does not fix this retained index.
3. **Repository and layout I/O.** Repository refresh still invokes Git per project. [Layout persistence](../../crates/tui/src/runtime.rs) rebuilds a layout and synchronously flushes changed bytes. Profile large project snapshots and replay terminal output with frequent layout changes. Keep crash recovery and project-label invalidation as correctness gates.
4. **Unmeasured paths.** Core types and transport framing were reviewed as boundaries. Protocols, journal durability, provider calls, network transport, remote SSH sessions and interactive frame pacing on a real terminal have no paired performance claim here. Linux and macOS should run the full suite and native benchmarks before release. The source review followed user paths across the five crates and vendored terminal code. The baseline included 277 tracked Rust files under the workspace crates.

## Reproduce on Windows x64

Use PowerShell 7 at the repository root with the MSVC Rust toolchain and 64-bit CPython 3.11 or newer. Start with an unused scratch directory. Allow room for two optimized builds. Only the benchmark example is copied into the baseline archive. The existing sidebar example is unchanged. The later Windows keyboard fallback only runs on interactive terminal entry and the final worktree path assertion only runs in tests. Neither was in the timed binaries.

```powershell
$ErrorActionPreference = 'Stop'
$root = (Get-Location).Path
$art = Join-Path $root 'target/perf-repro'
$old = Join-Path $art 'original'
New-Item -ItemType Directory -Path $old | Out-Null
git archive -o "$art/base.tar" 969191ef525b9221842817f4b6e64714f58b1e4f
tar -xf "$art/base.tar" -C $old
Copy-Item crates/tui/examples/performance_bench.rs "$old/crates/tui/examples/"
$env:CARGO_BUILD_JOBS = '2'
foreach ($side in 'before','after') {
    $src = if ($side -eq 'before') { $old } else { $root }
    $dest = Join-Path $art "build-$side"
    $common = @('--release','--locked','-p','hyperlattice',
                '--manifest-path',"$src/Cargo.toml",'--target-dir',$dest)
    cargo build @common --bin hyperlattice --example performance_bench --example sidebar_bench
    if ($LASTEXITCODE) { throw 'Release build failed' }
    Copy-Item "$dest/release/hyperlattice.exe" "$art/$side.exe"
    Copy-Item "$dest/release/examples/performance_bench.exe" "$art/bench-$side.exe"
    Copy-Item "$dest/release/examples/sidebar_bench.exe" "$art/sidebar-$side.exe"
    cargo test @common --no-run --example performance_bench --message-format=json > "$art/$side.jsonl"
    if ($LASTEXITCODE) { throw 'Allocation build failed' }
    $bin = Get-Content "$art/$side.jsonl" | ConvertFrom-Json |
        Where-Object { $_.target.name -eq 'performance_bench' -and $_.executable } |
        Select-Object -Last 1 -ExpandProperty executable
    Copy-Item -LiteralPath $bin -Destination "$art/alloc-$side.exe"
}
python -X utf8 scripts/bench-audit.py $art "$art/runs.csv" --rounds 5 --allocations "$art/allocations.csv"
```

The driver stops on timeout, nonzero exit, incorrect output, missing counters or hash differences. File paths and generated identifiers can vary between fresh fixtures. Compare the sides within one run. A single pilot under compilation load was excluded before the five paired rounds. No measured round was dropped.

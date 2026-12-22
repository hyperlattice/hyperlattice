# Phase 6 · Paired feature benchmark

There are no measured results here. This harness requires a local adapter for the agent environment under study. It does not select a provider, install hooks, start a daemon or publish data.

Use Python 3.10+ and Git 2.28+ from this directory. Run in a disposable, isolated environment with no unrelated credentials or data. Both the adapter and the submitted Python code execute with the runner's privileges. Temporary directories and Python isolated mode are **not a sandbox**. Restrict agent access to its assigned checkout, exclude tests and other workers' Git metadata, and arrange process-tree cleanup in the adapter.

```powershell
python run.py --model MODEL_REVISION --seed 42 --repeats 5 --out results/run01 --adapter python C:/absolute/path/adapter.py
python report.py results/run01
```

The first command creates a new output directory, schedules 30 trials (50 worker invocations) with these defaults and writes the report. The second regenerates it without invoking agents. Use absolute adapter paths because each worker starts in a different checkout. Put adapter arguments last. Keep credentials out of arguments, evidence and errors. Set `--timeout` before `--adapter` to override 900 seconds per process.

## Experimental controls

Each repeat of each pair is a block. A seeded shuffle orders three arms within it. The same model revision, block seed, common instruction and verbatim task text apply across arms. Each trial starts at a fresh Git base. The cart pair shares pricing logic and the records pair shares selection logic. Both deliberately stress changes to a common function signature. Results may differ greatly on loosely coupled tasks.

* **independent** launches A and B concurrently in separate Git worktrees with communication disabled.
* **loop** launches the same workers with a fresh shared Hyperlattice loop. Enable the actual loop integration for this arm only.
* **solo** launches one worker with A and B joined in that order in one prompt.

Pin the adapter, agent version, model settings, tool permissions, per-worker budget and machine across runs. Disable cross-trial memory and caches where possible. Record unavoidable differences, including seed support, search access and loop configuration. A scheduling seed reproduces the design, not the model output. Run IDs intentionally vary to isolate loop state.

## Adapter contract

Read one UTF-8 JSON object from stdin. Fields are `trial` (unique shared ID), `worker` (`a`, `b` or `both`), `model`, `seed`, `loop` (boolean) and `prompt`. Send only the prompt as the user task. Leave the final edit in `subject.py` without committing or changing branches. For loop trials, provision or join by trial ID, register distinct workers, wait for both to join before work and retain state until both finish. Do not leak information through shared logs, Git or other channels. Fail if requested instrumentation or isolation is unavailable.

Exit zero and emit exactly one JSON object on stdout with these required fields.

| Field | Meaning |
| --- | --- |
| `model`, `loop` | Actual model revision and loop enablement, checked against the request |
| `tokens` | Object containing nonnegative integer counts for `agent`, `loop`, `search` |
| `warnings` | Array of warning records, empty when none were raised |

Count input including cached input, output and reasoning tokens once using the provider's usage accounting. Partition into ordinary work, loop overhead and search overhead. Attribute search within the loop to search only. Include tool schemas, calls, returned context consumed by the model and auxiliary model usage. Reconcile categories with billed usage and document attribution. Assign shared costs once. Controls must have no loop or search overhead. Never substitute zero for unknown usage.

Count each distinct warning to a worker once, excluding retries. Each record requires boolean `mattered` and a nonempty `evidence` string. Mark true only when an observed subsequent change of action addresses the warned overlap, such as deferring an edit or splitting responsibilities. Record the warning and action or absence of response for audit. This measures behavior, not proven conflicts avoided. Return nonzero for infrastructure failures. A worker finishing without edits is a valid observation with actual usage.

## Scoring and publication

The runner commits only the submitted file, fast-forwards to A and merges B with Git's default strategy, without manual repairs. Solo uses its single submission. Conflicts block all suites and count as two failed features. Otherwise each feature suite and the combined suite run independently against the merged file with a ten-second limit each. Timeouts and nonzero exits fail that suite. Integrated success requires all three. Wall time spans worker launch through scoring, including adapter setup and merge. Raw rows also retain worker-stage elapsed time.

The manifest records the schedule, environment and input hashes. Numbered directories preserve requests, submissions and merged files including conflict markers. The JSONL rows retain measurements and errors in schedule order. Adapter errors cause a nonzero runner exit. The report excludes the entire affected block and labels incomplete runs. Investigate errors before drawing conclusions and retain failed attempts.

Predeclare the repeat count and minimum useful improvement before collecting data. Compare loop against independent first, then solo. Inspect per-pair regressions, combined correctness, time, cost and warning evidence alongside the pooled difference. Publish the reviewed report, manifest, adapter version and settings, sanitized trial rows and limitations even for ties or losses. Keep raw agent output private pending review. Publication and real-agent runs remain separate steps.

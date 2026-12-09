#!/usr/bin/env python3
"""Compare Hyperlattice filesystem-watcher benchmark binaries.

The binaries are normally `cargo build --release -p hyperlattice --example watch_bench`
outputs copied from baseline and candidate worktrees. Runs are interleaved and use
identical regenerated inputs.
"""

import argparse
import json
import shutil
import statistics
import subprocess
import sys
import time
import unicodedata
from pathlib import Path

WORKLOADS = {
    "everyday": {
        "writes": 12,
        "files": 1,
        "generated_writes": 4,
        "ignored_writes": 4,
        "write_bytes": 256,
        "debounce_ms": 50,
        "settle_ms": 150,
        "unicode": False,
    },
    "stress": {
        "writes": 240,
        "files": 1,
        "generated_writes": 240,
        "ignored_writes": 80,
        "write_bytes": 1024,
        "debounce_ms": 100,
        "settle_ms": 200,
        "unicode": True,
    },
}


def prepare(root, workload):
    shutil.rmtree(root, ignore_errors=True)
    for directory in ["src", "target", "node_modules", "ignored"]:
        (root / directory).mkdir(parents=True)
    for index in range(120):
        (root / "src" / f"seed-{index}.txt").write_text(f"seed {index}\n")
    for index in range(workload["generated_writes"]):
        directory = "target" if index % 2 == 0 else "node_modules"
        (root / directory / f"generated-{index}.txt").write_text("seed\n")
    for index in range(workload["ignored_writes"]):
        (root / "ignored" / f"ignored-{index}.txt").write_text("seed\n")
    stem = "café" if workload["unicode"] else "file"
    for index in range(workload["files"]):
        (root / "src" / f"{stem}-{index}.txt").write_text("seed\n")


def run_one(binary, root, workload):
    stderr = root.parent / "watch-time.stderr"
    command = ["/usr/bin/time"]
    darwin = sys.platform == "darwin"
    if darwin:
        command.append("-l")
    else:
        command.extend(["-f", "elapsed=%e maxrss_kb=%M"])
    command.append(str(binary))
    command.extend(
        [
            "--root",
            str(root),
            "--writes",
            str(workload["writes"]),
            "--files",
            str(workload["files"]),
            "--generated-writes",
            str(workload["generated_writes"]),
            "--ignored-writes",
            str(workload["ignored_writes"]),
            "--write-bytes",
            str(workload["write_bytes"]),
            "--debounce-ms",
            str(workload["debounce_ms"]),
            "--settle-ms",
            str(workload["settle_ms"]),
        ]
    )
    if workload["unicode"]:
        command.append("--unicode")
    with stderr.open("wb") as errors:
        start = time.perf_counter()
        proc = subprocess.run(command, stdout=subprocess.PIPE, stderr=errors, timeout=30)
        wall = time.perf_counter() - start
    if proc.returncode != 0:
        raise RuntimeError(
            f"{binary} exited {proc.returncode}: {stderr.read_text(errors='replace')[-1000:]}"
        )
    payload = json.loads(proc.stdout.decode().strip().splitlines()[-1])
    text = stderr.read_text(errors="replace")
    if darwin:
        maxrss_kb = 0
        for line in text.splitlines():
            parts = line.split()
            if len(parts) >= 5 and parts[-4:] == ["maximum", "resident", "set", "size"]:
                maxrss_kb = int(parts[0]) // 1024
    else:
        values = dict(token.split("=", 1) for token in text.split() if "=" in token)
        maxrss_kb = int(values.get("maxrss_kb", "0"))
    payload["wall_ms"] = wall * 1000.0
    payload["maxrss_kb"] = maxrss_kb
    payload["normalized_names"] = [
        unicodedata.normalize("NFC", name) for name in payload["changed_names"]
    ]
    return payload


def median_spread(rows, key):
    values = sorted(row[key] for row in rows)
    return statistics.median(values), values[0], values[-1]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--baseline", required=True, type=Path)
    parser.add_argument("--candidate", required=True, type=Path)
    parser.add_argument("--work", required=True, type=Path)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--workload", choices=sorted(WORKLOADS), required=True)
    parser.add_argument("--json-out", required=True, type=Path)
    args = parser.parse_args()
    if args.runs < 1:
        raise SystemExit("--runs must be positive")
    workload = WORKLOADS[args.workload]
    root = args.work / "watched-tree"
    prepare(root, workload)
    run_one(args.baseline, root, workload)
    rows = []
    for index in range(args.runs):
        order = ["baseline", "candidate"] if index % 2 == 0 else ["candidate", "baseline"]
        for side in order:
            binary = args.baseline if side == "baseline" else args.candidate
            result = run_one(binary, root, workload)
            result["side"] = side
            result["run"] = index
            rows.append(result)
            print(f"{args.workload} round {index + 1}/{args.runs}: {side} complete")
    baseline = [row for row in rows if row["side"] == "baseline"]
    candidate = [row for row in rows if row["side"] == "candidate"]
    for row in baseline + candidate:
        expected = sorted(unicodedata.normalize("NFC", f"src/{'café' if workload['unicode'] else 'file'}-{index}.txt") for index in range(workload["files"]))
        if sorted(row["normalized_names"]) != expected:
            raise RuntimeError(
                f"changed paths differ from workload expectation for {row['side']} run {row['run']}: {sorted(row['normalized_names'])!r}"
            )
    output = {
        "workload": args.workload,
        "parameters": workload,
        "runs": args.runs,
        "rows": rows,
        "summary": {},
    }
    for key in ["elapsed_ms", "write_ms", "wall_ms", "maxrss_kb"]:
        base_med, base_min, base_max = median_spread(baseline, key)
        cand_med, cand_min, cand_max = median_spread(candidate, key)
        output["summary"][key] = {
            "baseline_median": base_med,
            "baseline_spread": [base_min, base_max],
            "candidate_median": cand_med,
            "candidate_spread": [cand_min, cand_max],
            "ratio_candidate_over_baseline": cand_med / base_med if base_med else None,
        }
    args.json_out.parent.mkdir(parents=True, exist_ok=True)
    args.json_out.write_text(json.dumps(output, indent=2) + "\n")
    print("metric | baseline median (spread) | candidate median (spread) | candidate/baseline")
    print("--- | ---: | ---: | ---:")
    for key, row in output["summary"].items():
        print(
            f"{key} | {row['baseline_median']:.3f} ({row['baseline_spread'][0]:.3f}-{row['baseline_spread'][1]:.3f}) | "
            f"{row['candidate_median']:.3f} ({row['candidate_spread'][0]:.3f}-{row['candidate_spread'][1]:.3f}) | "
            f"{row['ratio_candidate_over_baseline']:.3f}x"
        )


if __name__ == "__main__":
    main()

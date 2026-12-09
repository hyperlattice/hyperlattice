#!/usr/bin/env python3
"""Paired large-composer-paste benchmark for release builds.

Both binaries receive the same deterministic paste size and render the same
number of frames. The baseline inserts the paste inline; the candidate uses the
normal runtime preparation path, which may convert it to a file attachment.
"""

import argparse
import hashlib
import json
import re
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

STDOUT_RE = re.compile(r"composer_bytes=(\d+) frames=(\d+) avg_ms=([0-9.]+)")


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def run_once(binary, size, frames, time_file):
    command = [
        "/usr/bin/time",
        "-f",
        "%e %M",
        "-o",
        str(time_file),
        str(binary),
        str(size),
        str(frames),
    ]
    started = time.perf_counter()
    completed = subprocess.run(
        command,
        check=True,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    elapsed = time.perf_counter() - started
    match = STDOUT_RE.fullmatch(completed.stdout.strip())
    if not match:
        raise RuntimeError(f"unexpected benchmark output: {completed.stdout!r}")
    out_size, out_frames, avg_ms = match.groups()
    if int(out_size) != size or int(out_frames) != frames:
        raise RuntimeError(
            f"benchmark shape mismatch: expected {size}/{frames}, got {out_size}/{out_frames}"
        )
    timing = time_file.read_text().strip().split()
    if len(timing) != 2:
        raise RuntimeError(f"unexpected /usr/bin/time output: {timing!r}")
    return {
        "elapsed_seconds": elapsed,
        "peak_rss_bytes": int(timing[1]) * 1024,
        "avg_frame_ms": float(avg_ms),
        "stdout": completed.stdout.strip(),
        "command": command,
    }


def summarize(runs, key):
    values = [run[key] for run in runs]
    return {
        "median": statistics.median(values),
        "min": min(values),
        "max": max(values),
        "spread": max(values) - min(values),
        "values": values,
    }


def compare(baseline, candidate, key):
    base = summarize(baseline, key)
    candidate_summary = summarize(candidate, key)
    paired = [
        before[key] / after[key] for before, after in zip(baseline, candidate)
    ]
    return {
        "baseline": base,
        "candidate": candidate_summary,
        "pooled_median_improvement": base["median"] / candidate_summary["median"],
        "paired_improvement": {
            "median": statistics.median(paired),
            "min": min(paired),
            "max": max(paired),
            "values": paired,
        },
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--sizes", default="32768,1048576,8388608")
    parser.add_argument("--frames", type=int, default=200)
    parser.add_argument("--runs", type=int, default=5)
    args = parser.parse_args()
    sizes = [int(value) for value in args.sizes.split(",") if value]
    if args.frames < 1 or args.runs < 1 or not sizes:
        raise SystemExit("sizes, frames, and runs must be positive")

    result = {
        "benchmark": "composer large paste render",
        "frames": args.frames,
        "runs_per_side": args.runs,
        "cache_conditions": "one unmeasured warm-up per binary and size, then alternating fresh processes",
        "binaries": {
            "baseline": {
                "path": str(args.baseline),
                "sha256": sha256(args.baseline),
            },
            "candidate": {
                "path": str(args.candidate),
                "sha256": sha256(args.candidate),
            },
        },
        "workloads": {},
    }
    with tempfile.TemporaryDirectory(prefix="composer-paste-bench-") as temp:
        time_file = Path(temp) / "time.txt"
        for size in sizes:
            # Warm both sides once so neither benefits from first-use binary or
            # dependency page-cache effects.
            run_once(args.baseline, size, args.frames, time_file)
            run_once(args.candidate, size, args.frames, time_file)
            sides = {"baseline": [], "candidate": []}
            for run in range(args.runs):
                order = ("baseline", "candidate") if run % 2 == 0 else ("candidate", "baseline")
                for side in order:
                    binary = args.baseline if side == "baseline" else args.candidate
                    measurement = run_once(binary, size, args.frames, time_file)
                    measurement["run"] = run
                    sides[side].append(measurement)
            comparisons = {
                key: compare(sides["baseline"], sides["candidate"], key)
                for key in ("elapsed_seconds", "avg_frame_ms", "peak_rss_bytes")
            }
            result["workloads"][str(size)] = {
                "bytes": size,
                "runs": sides,
                "comparison": comparisons,
            }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps({
        "output": str(args.output),
        "workloads": {
            size: {
                key: result["workloads"][size]["comparison"][key]["paired_improvement"]["median"]
                for key in ("elapsed_seconds", "avg_frame_ms", "peak_rss_bytes")
            }
            for size in result["workloads"]
        },
    }, indent=2))


if __name__ == "__main__":
    main()

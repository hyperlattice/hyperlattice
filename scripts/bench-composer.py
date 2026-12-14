#!/usr/bin/env python3
"""Measure end-to-end composer paste ingestion and subsequent redraw cost."""

import argparse
import json
import statistics
import subprocess
import time
from pathlib import Path


def run(binary: str, size: int, frames: int, verify: bool = False) -> dict:
    command = [
        "/usr/bin/time",
        "-f",
        "elapsed=%e maxrss_kb=%M",
        binary,
        str(size),
        str(frames),
    ]
    if verify:
        command.append("verify")
    started = time.perf_counter()
    proc = subprocess.run(command, text=True, capture_output=True, check=True)
    wall = time.perf_counter() - started
    text = proc.stdout + proc.stderr
    elapsed = None
    maxrss = None
    paste_ms = None
    render_ms = None
    equivalent = None
    for line in text.splitlines():
        if line.startswith("composer_bytes="):
            for part in line.split():
                if part.startswith("paste_ms="):
                    paste_ms = float(part.split("=", 1)[1])
                elif part.startswith("avg_ms="):
                    render_ms = float(part.split("=", 1)[1])
                elif part.startswith("equivalent="):
                    equivalent = part.split("=", 1)[1] == "true"
        elif line.startswith("elapsed="):
            first, second = line.split()
            elapsed = float(first.split("=", 1)[1])
            maxrss = int(second.split("=", 1)[1])
    if elapsed is None or maxrss is None:
        raise RuntimeError(f"missing time output for {binary} {size}: {text}")
    return {
        "elapsed_s": wall,
        "coarse_elapsed_s": elapsed,
        "maxrss_kb": maxrss,
        "paste_ms": paste_ms,
        "render_ms": render_ms,
        "work_ms": (
            paste_ms + render_ms * frames
            if paste_ms is not None and render_ms is not None
            else None
        ),
        "equivalent": equivalent,
    }


def summarize(rows: list[dict]) -> dict:
    elapsed = [row["elapsed_s"] for row in rows]
    rss = [row["maxrss_kb"] for row in rows]
    paste = [row["paste_ms"] for row in rows if row["paste_ms"] is not None]
    render = [row["render_ms"] for row in rows if row["render_ms"] is not None]
    work = [row["work_ms"] for row in rows if row["work_ms"] is not None]
    return {
        "runs": len(rows),
        "median_elapsed_s": statistics.median(elapsed),
        "elapsed_spread_s": max(elapsed) - min(elapsed),
        "min_elapsed_s": min(elapsed),
        "max_elapsed_s": max(elapsed),
        "peak_rss_kb": max(rss),
        "median_rss_kb": statistics.median(rss),
        "median_paste_ms": statistics.median(paste) if paste else None,
        "paste_spread_ms": max(paste) - min(paste) if paste else None,
        "median_render_ms": statistics.median(render) if render else None,
        "render_spread_ms": max(render) - min(render) if render else None,
        "median_work_ms": statistics.median(work) if work else None,
        "work_spread_ms": max(work) - min(work) if work else None,
        "raw": rows,
    }


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--baseline", required=True)
    parser.add_argument("--candidate", required=True)
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--frames", type=int, default=20)
    parser.add_argument("--sizes", type=int, nargs="+", default=[20_000, 5_000_000, 20_000_000])
    parser.add_argument("--json", type=Path)
    args = parser.parse_args()

    result = {
        "benchmark": "composer-paste",
        "rounds": args.rounds,
        "frames": args.frames,
        "warmups_per_side": 1,
        "sizes": {},
    }
    for size in args.sizes:
        for binary in (args.baseline, args.candidate):
            run(binary, size, args.frames)
        rows = {"baseline": [], "candidate": []}
        for round_index in range(args.rounds):
            order = (("baseline", args.baseline), ("candidate", args.candidate))
            if round_index % 2:
                order = tuple(reversed(order))
            for name, binary in order:
                row = run(binary, size, args.frames)
                row["round"] = round_index
                rows[name].append(row)
        verification = None
        if size >= 32 * 1024:
            verification = run(args.candidate, size, 1, verify=True)
        entry = {
            "baseline": summarize(rows["baseline"]),
            "candidate": summarize(rows["candidate"]),
            "candidate_output_equivalent": verification["equivalent"] if verification else None,
        }
        for metric in (
            "median_elapsed_s",
            "peak_rss_kb",
            "median_paste_ms",
            "median_render_ms",
            "median_work_ms",
        ):
            base = entry["baseline"][metric]
            candidate = entry["candidate"][metric]
            entry[metric + "_ratio"] = (
                candidate / base
                if base is not None and base != 0 and candidate is not None
                else None
            )
            entry[metric + "_improvement"] = (
                base / candidate
                if base is not None and candidate is not None and candidate != 0
                else None
            )
        result["sizes"][str(size)] = entry

    text = json.dumps(result, indent=2)
    if args.json:
        args.json.parent.mkdir(parents=True, exist_ok=True)
        args.json.write_text(text + "\n")
    print(text)


if __name__ == "__main__":
    main()

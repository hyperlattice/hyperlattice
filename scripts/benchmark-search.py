#!/usr/bin/env python3
"""Generate a deterministic transcript benchmark and compare CLI search measurements."""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import sys
import time

CACHE_NAME = "recent-search-v1.bin"


def transcript_fixture(root: Path, sessions: int, turns: int, output_bytes: int) -> Path:
    home = root / "home"
    manifest_path = root / "manifest.json"
    manifest = {
        "sessions": sessions,
        "turns": turns,
        "output_bytes": output_bytes,
        "format": 2,
    }
    if manifest_path.is_file() and json.loads(manifest_path.read_text()) == manifest:
        return home

    shutil.rmtree(root, ignore_errors=True)
    store = home / ".codex" / "sessions" / "2026" / "01" / "01"
    store.mkdir(parents=True)
    (home / ".codex" / "auth.json").write_text('{"token":"benchmark"}\n')
    words = (
        "compiler output module warning test failure cache behavior parser index "
        "worker snapshot latency memory checksum artifact pipeline validation"
    ).split()

    def output_seed(session: int) -> str:
        state = 0x9E3779B97F4A7C15 ^ (session + 1)
        pieces = []
        length = 0
        while length < 8192:
            state ^= (state << 13) & 0xFFFFFFFFFFFFFFFF
            state ^= state >> 7
            state ^= (state << 17) & 0xFFFFFFFFFFFFFFFF
            state &= 0xFFFFFFFFFFFFFFFF
            word = words[state % len(words)]
            piece = f"{word}-{state % 65521:x} "
            pieces.append(piece)
            length += len(piece)
        return "".join(pieces)

    needle_session = sessions // 2
    needle_turn = max(0, turns - 56)

    for session in range(sessions):
        seed = output_seed(session)
        chunk = (seed * (output_bytes // len(seed) + 1))[:output_bytes]
        lines = [
            json.dumps(
                {
                    "type": "session_meta",
                    "payload": {
                        "id": f"stress-{session:03d}",
                        "cwd": "/tmp/hyperlattice-search-benchmark/project",
                    },
                }
            )
        ]
        for turn in range(turns):
            question = (
                f" investigate cache lane {session} turn {turn} "
                "with indexing pipeline validation "
            )
            if session == needle_session and turn == needle_turn:
                question += " rareneedle-9f3f benchmark target "
            lines.extend(
                [
                    json.dumps(
                        {
                            "type": "response_item",
                            "payload": {
                                "type": "message",
                                "role": "user",
                                "content": [{"type": "input_text", "text": question}],
                            },
                        }
                    ),
                    json.dumps(
                        {
                            "type": "response_item",
                            "payload": {
                                "type": "message",
                                "role": "assistant",
                                "content": [
                                    {
                                        "type": "output_text",
                                        "text": "reviewed parser behavior and measured transcript indexing throughput "
                                        + str(turn),
                                    }
                                ],
                            },
                        }
                    ),
                    json.dumps(
                        {
                            "type": "response_item",
                            "payload": {
                                "type": "function_call",
                                "name": "shell",
                                "call_id": f"c-{session}-{turn}",
                                "arguments": json.dumps({"command": f"hyperlattice test {turn}"}),
                            },
                        }
                    ),
                    json.dumps(
                        {
                            "type": "response_item",
                            "payload": {
                                "type": "function_call_output",
                                "call_id": f"c-{session}-{turn}",
                                "output": chunk + str(turn),
                            },
                        }
                    ),
                ]
            )
        (store / f"rollout-2026-01-01T00-00-{session:04d}.jsonl").write_text(
            "\n".join(lines) + "\n"
        )
    root.mkdir(parents=True, exist_ok=True)
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n")
    return home


def measure(binary: Path, home: Path, query: str) -> tuple[float, int, bytes]:
    env = os.environ.copy()
    env["HOME"] = str(home)
    command = [
        "/usr/bin/time",
        "-f",
        "__peak_rss_kb=%M",
        str(binary),
        "sessions",
        "--search",
        query,
        "--json",
    ]
    started = time.perf_counter()
    completed = subprocess.run(
        command,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=env,
        check=False,
    )
    elapsed_ms = (time.perf_counter() - started) * 1000
    if completed.returncode != 0:
        raise RuntimeError(completed.stderr.decode(errors="replace"))
    rss = None
    for line in completed.stderr.decode(errors="replace").splitlines():
        if line.startswith("__peak_rss_kb="):
            rss = int(line.removeprefix("__peak_rss_kb="))
    if rss is None:
        raise RuntimeError("could not read peak RSS measurement")
    return elapsed_ms, rss, completed.stdout


def median_run(binary: Path, home: Path, query: str, runs: int) -> dict:
    measurements = [measure(binary, home, query) for _ in range(runs)]
    return {
        "ms": statistics.median(item[0] for item in measurements),
        "peak_kib": statistics.median(item[1] for item in measurements) / 1024,
        "output": measurements[0][2],
    }


def row(name: str, baseline: dict, candidate: dict) -> dict:
    return {
        "scenario": name,
        "baseline_ms": round(baseline["ms"], 3),
        "candidate_ms": round(candidate["ms"], 3),
        "speedup": round(baseline["ms"] / candidate["ms"], 2),
        "baseline_peak_mib": round(baseline["peak_kib"], 2),
        "candidate_peak_mib": round(candidate["peak_kib"], 2),
        "peak_reduction": round(baseline["peak_kib"] / candidate["peak_kib"], 2),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--root", type=Path, default=Path("/tmp/hyperlattice-search-benchmark"))
    parser.add_argument("--sessions", type=int, default=200)
    parser.add_argument("--turns", type=int, default=1000)
    parser.add_argument("--output-bytes", type=int, default=6784)
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--rare-query", default="rareneedle-9f3f")
    parser.add_argument("--absent-query", default="zz-absent-needle-8x")
    parser.add_argument("--json", action="store_true", help="print machine-readable results")
    args = parser.parse_args()

    home = transcript_fixture(args.root, args.sessions, args.turns, args.output_bytes)
    cache = home / ".local" / "share" / "hyperlattice" / CACHE_NAME

    baseline_rare = median_run(args.baseline, home, args.rare_query, args.runs)
    baseline_absent = median_run(args.baseline, home, args.absent_query, args.runs)

    cache.unlink(missing_ok=True)
    cold_measurements = []
    for _ in range(args.runs):
        cache.unlink(missing_ok=True)
        cold_measurements.append(measure(args.candidate, home, args.rare_query))
    candidate_cold = {
        "ms": statistics.median(item[0] for item in cold_measurements),
        "peak_kib": statistics.median(item[1] for item in cold_measurements) / 1024,
        "output": cold_measurements[0][2],
    }

    candidate_rare = median_run(args.candidate, home, args.rare_query, args.runs)
    first_absent_measurements = []
    for run in range(args.runs):
        first_absent_measurements.append(
            measure(args.candidate, home, f"{args.absent_query}-{run}")
        )
    candidate_first_absent = {
        "ms": statistics.median(item[0] for item in first_absent_measurements),
        "peak_kib": statistics.median(item[1] for item in first_absent_measurements) / 1024,
        "output": first_absent_measurements[0][2],
    }
    candidate_absent = median_run(args.candidate, home, args.absent_query, args.runs)

    if candidate_rare["output"] != baseline_rare["output"]:
        raise RuntimeError("rare-query output differs")
    if candidate_absent["output"] != baseline_absent["output"]:
        raise RuntimeError("absent-query output differs")
    if candidate_first_absent["output"] != baseline_absent["output"]:
        raise RuntimeError("first-absent-query output differs")

    rows = [
        row("cold rare query", baseline_rare, candidate_cold),
        row("warm rare query", baseline_rare, candidate_rare),
        row("first absent query", baseline_absent, candidate_first_absent),
        row("warm absent query", baseline_absent, candidate_absent),
    ]
    if args.json:
        print(json.dumps(rows, indent=2))
    else:
        print(
            f"{'scenario':<19} {'baseline ms':>11} {'candidate ms':>12} "
            f"{'speedup':>8} {'baseline MiB':>12} {'candidate MiB':>13} {'peak reduction':>15}"
        )
        for item in rows:
            print(
                f"{item['scenario']:<19} {item['baseline_ms']:>11.3f} "
                f"{item['candidate_ms']:>12.3f} {item['speedup']:>7.2f}x "
                f"{item['baseline_peak_mib']:>11.2f} {item['candidate_peak_mib']:>12.2f} "
                f"{item['peak_reduction']:>14.2f}x"
            )
    return 0


if __name__ == "__main__":
    sys.exit(main())

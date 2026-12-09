#!/usr/bin/env python3
"""Benchmark the user-facing `mux cwd` workflow on isolated mux servers."""

import argparse
import json
import os
import shutil
import statistics
import subprocess
import sys
import time
from pathlib import Path


def parse_time(stderr):
    if sys.platform == "darwin":
        elapsed = None
        maxrss = None
        for line in stderr.splitlines():
            parts = line.split()
            if len(parts) >= 6 and parts[1] == "real":
                elapsed = float(parts[0])
            if len(parts) >= 5 and parts[-4:] == ["maximum", "resident", "set", "size"]:
                maxrss = int(parts[0])
        return elapsed, maxrss
    values = dict(token.split("=", 1) for token in stderr.split() if "=" in token)
    return float(values["elapsed"]), int(values["maxrss_kb"]) * 1024


def run_cli(binary, home, args, timeout=10):
    command = [str(binary), "--home", str(home), "mux", *args]
    proc = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=timeout)
    if proc.returncode != 0:
        raise RuntimeError(
            f"{' '.join(command)} exited {proc.returncode}: {proc.stderr.decode(errors='replace')[-1000:]}"
        )
    return proc.stdout


def run_timed(binary, home, args):
    if sys.platform == "darwin":
        command = ["/usr/bin/time", "-l"]
    else:
        command = ["/usr/bin/time", "-f", "elapsed=%e maxrss_kb=%M"]
    command.extend([str(binary), "--home", str(home), "mux", *args])
    start = time.perf_counter()
    proc = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=10)
    wall = time.perf_counter() - start
    stderr = proc.stderr.decode(errors="replace")
    if proc.returncode != 0:
        raise RuntimeError(f"timed command exited {proc.returncode}: {stderr[-1000:]}")
    elapsed, maxrss = parse_time(stderr)
    return {
        "stdout": proc.stdout.decode(errors="replace"),
        "elapsed_ms": wall * 1000.0,
        "time_real_ms": elapsed * 1000.0,
        "maxrss_bytes": maxrss,
    }


def server_status(binary, home):
    return json.loads(run_cli(binary, home, ["server", "status", "--json"]))


def setup(binary, home, pane_cwd):
    shutil.rmtree(home, ignore_errors=True)
    home.mkdir(parents=True)
    run_cli(binary, home, ["new", "bench", "--cwd", str(pane_cwd)])
    deadline = time.time() + 5
    expected = os.path.realpath(pane_cwd)
    while time.time() < deadline:
        result = run_timed(binary, home, ["cwd"])
        if result["stdout"].strip() == expected:
            return result["stdout"].strip()
        time.sleep(0.05)
    raise RuntimeError(f"pane cwd did not settle to {expected}")


def summarize(rows, key):
    values = sorted(row[key] for row in rows)
    return {
        "median": statistics.median(values),
        "spread": [values[0], values[-1]],
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--baseline", required=True, type=Path)
    parser.add_argument("--candidate", required=True, type=Path)
    parser.add_argument("--work", required=True, type=Path)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--queries", type=int, default=20)
    parser.add_argument("--json-out", required=True, type=Path)
    args = parser.parse_args()

    pane_cwd = args.work / "pane-cwd"
    shutil.rmtree(args.work, ignore_errors=True)
    pane_cwd.mkdir(parents=True)
    expected = os.path.realpath(pane_cwd)
    homes = {}
    outputs = {}
    rows = []
    server_memory = {}
    try:
        for side, binary in [("baseline", args.baseline), ("candidate", args.candidate)]:
            home = args.work / f"home-{side}"
            homes[side] = home
            outputs[side] = setup(binary, home, pane_cwd)
            status = server_status(binary, home)
            server_memory[side] = {"before_bytes": status.get("memory_bytes")}
        if outputs["baseline"] != expected or outputs["candidate"] != expected:
            raise RuntimeError(f"cwd outputs differ from expected {expected}: {outputs}")

        for round_index in range(args.rounds):
            order = ["baseline", "candidate"] if round_index % 2 == 0 else ["candidate", "baseline"]
            for side in order:
                binary = args.baseline if side == "baseline" else args.candidate
                home = homes[side]
                for query in range(args.queries):
                    for operation in ["cwd", "server-status", "ping"]:
                        operation_args = ["server", "status", "--json"] if operation == "server-status" else [operation]
                        row = run_timed(binary, home, operation_args)
                        row.update(
                            side=side,
                            round=round_index,
                            query=query,
                            operation=operation,
                        )
                        if operation == "cwd" and row["stdout"].strip() != expected:
                            raise RuntimeError(f"unexpected cwd output: {row['stdout']!r}")
                        if operation == "server-status":
                            status = json.loads(row["stdout"])
                            required = {"version", "pid", "endpoint", "sessions", "panes", "memory_bytes", "started"}
                            if not required.issubset(status) or not status.get("memory_bytes"):
                                raise RuntimeError(f"invalid server status: {row['stdout']!r}")
                        if operation == "ping" and not row["stdout"].startswith("mux server rtt: "):
                            raise RuntimeError(f"unexpected ping output: {row['stdout']!r}")
                        row.pop("stdout")
                        rows.append(row)
        for side, binary in [("baseline", args.baseline), ("candidate", args.candidate)]:
            status = server_status(binary, homes[side])
            server_memory[side]["after_bytes"] = status.get("memory_bytes")
            server_memory[side]["pid"] = status.get("pid")
    finally:
        for side, home in homes.items():
            binary = args.baseline if side == "baseline" else args.candidate
            subprocess.run(
                [str(binary), "--home", str(home), "mux", "server", "stop"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=5,
            )

    output = {
        "rounds": args.rounds,
        "queries": args.queries,
        "expected_cwd": expected,
        "server_memory": server_memory,
        "rows": rows,
        "summary": {},
    }
    for operation in ["cwd", "server-status", "ping"]:
        for key in ["elapsed_ms", "maxrss_bytes"]:
            operation_rows = [row for row in rows if row["operation"] == operation]
            baseline = summarize(
                [row for row in operation_rows if row["side"] == "baseline"], key
            )
            candidate = summarize(
                [row for row in operation_rows if row["side"] == "candidate"], key
            )
            output["summary"].setdefault(operation, {})[key] = {
                "baseline": baseline,
                "candidate": candidate,
                "ratio_candidate_over_baseline": candidate["median"] / baseline["median"] if baseline["median"] else None,
            }
    args.json_out.parent.mkdir(parents=True, exist_ok=True)
    args.json_out.write_text(json.dumps(output, indent=2) + "\n")
    print("operation metric | baseline median (spread) | candidate median (spread) | candidate/baseline")
    print("--- | ---: | ---: | ---:")
    for operation, metrics in output["summary"].items():
        for key, row in metrics.items():
            ratio = row["ratio_candidate_over_baseline"]
            ratio_text = f"{ratio:.3f}x" if ratio is not None else "n/a"
            print(
                f"{operation} {key} | {row['baseline']['median']:.3f} "
                f"({row['baseline']['spread'][0]:.3f}-{row['baseline']['spread'][1]:.3f}) | "
                f"{row['candidate']['median']:.3f} "
                f"({row['candidate']['spread'][0]:.3f}-{row['candidate']['spread'][1]:.3f}) | "
                f"{ratio_text}"
            )
    for side, memory in server_memory.items():
        print(f"{side} server rss before/after bytes: {memory['before_bytes']}/{memory['after_bytes']}")


if __name__ == "__main__":
    main()

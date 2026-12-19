#!/usr/bin/env python3
"""Compare mux-server pane scaling memory and thread cost with the same client."""

import argparse
import json
import os
import re
import statistics
import subprocess
import tempfile
import threading
import time
from pathlib import Path


def rss_kb(pid):
    try:
        text = Path(f"/proc/{pid}/status").read_text()
    except (FileNotFoundError, ProcessLookupError):
        return 0
    match = re.search(r"VmRSS:\s+(\d+) kB", text)
    return int(match.group(1)) if match else 0


def thread_count(pid):
    try:
        return len(os.listdir(f"/proc/{pid}/task"))
    except (FileNotFoundError, ProcessLookupError):
        return 0


def mux_cli(binary, home, endpoint, token, *args):
    env = os.environ.copy()
    env["HYPERLATTICE_MUX_ENDPOINT"] = endpoint
    env["HYPERLATTICE_MUX_TOKEN"] = token
    output = subprocess.check_output(
        [binary, "--home", home, "mux", *args],
        env=env,
        stderr=subprocess.DEVNULL,
        text=True,
    )
    return output.strip().splitlines()[-1]


def run(server_binary, client_binary, panes):
    with tempfile.TemporaryDirectory(prefix="hlmux-scale-") as home:
        root = Path(home) / "mux"
        root.mkdir()
        server = subprocess.Popen(
            [server_binary, "--root", str(root), "--scrollback", "0"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        peak_rss = 0
        stop_sampling = False

        def sample_rss():
            nonlocal peak_rss
            while not stop_sampling and server.poll() is None:
                peak_rss = max(peak_rss, rss_kb(server.pid))
                time.sleep(0.005)

        try:
            for _ in range(200):
                if (root / "server.json").exists():
                    break
                time.sleep(0.01)
            metadata = json.loads((root / "server.json").read_text())
            endpoint = metadata["endpoint"]
            token = metadata["token"]
            session_output = mux_cli(
                client_binary,
                home,
                endpoint,
                token,
                "new",
                "bench",
                "--shell-none=none",
                "--scrollback",
                "0",
                "--",
                "/bin/bash",
                "-i",
            )
            session = session_output.split(":", 1)[-1]
            time.sleep(0.2)
            before_rss = rss_kb(server.pid)
            before_threads = thread_count(server.pid)

            sampler = threading.Thread(target=sample_rss)
            sampler.start()
            started = time.perf_counter()
            for _ in range(panes - 1):
                mux_cli(
                    client_binary,
                    home,
                    endpoint,
                    token,
                    "run",
                    "--session",
                    session,
                    "--focus=false",
                    "--shell-none=none",
                    "--scrollback",
                    "0",
                    "--",
                    "/bin/bash",
                    "-i",
                )
            elapsed_ms = (time.perf_counter() - started) * 1000
            time.sleep(0.2)
            stop_sampling = True
            sampler.join()
            after_rss = rss_kb(server.pid)
            after_threads = thread_count(server.pid)
            return {
                "panes": panes,
                "elapsed_ms": elapsed_ms,
                "before_rss_bytes": before_rss * 1024,
                "after_rss_bytes": after_rss * 1024,
                "delta_rss_bytes": (after_rss - before_rss) * 1024,
                "peak_rss_bytes": max(peak_rss, after_rss) * 1024,
                "before_threads": before_threads,
                "after_threads": after_threads,
            }
        finally:
            stop_sampling = True
            server.terminate()
            try:
                server.wait(timeout=2)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait()


def summarize(rows):
    keys = (
        "elapsed_ms",
        "delta_rss_bytes",
        "peak_rss_bytes",
        "after_threads",
    )
    return {
        key: {
            "median": statistics.median(row[key] for row in rows),
            "min": min(row[key] for row in rows),
            "max": max(row[key] for row in rows),
        }
        for key in keys
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--baseline", required=True)
    parser.add_argument("--candidate", required=True)
    parser.add_argument("--client", required=True)
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--panes", type=int, default=100)
    parser.add_argument("--json-out")
    args = parser.parse_args()

    results = {"baseline": [], "candidate": [], "command": vars(args)}
    for index in range(args.runs):
        order = ("baseline", "candidate") if index % 2 == 0 else ("candidate", "baseline")
        for side in order:
            binary = args.baseline if side == "baseline" else args.candidate
            results[side].append(run(binary, args.client, args.panes))
    for side in ("baseline", "candidate"):
        results[f"{side}_summary"] = summarize(results[side])

    output = json.dumps(results, indent=2)
    if args.json_out:
        Path(args.json_out).write_text(output + "\n")
    print(output)


if __name__ == "__main__":
    main()

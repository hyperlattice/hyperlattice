#!/usr/bin/env python3
"""Reproducible batch-mode benchmark for Hyperlattice CLI binaries.

Supports macOS and Linux /usr/bin/time. The generated corpus is deterministic: same
file bytes, sizes, and modification times for every run.
"""

import argparse
import hashlib
import json
import os
import shutil
import statistics
import subprocess
import sys
import platform
import time
from pathlib import Path

DERIVED = [
    "history-scan",
    "session-search",
    "export-cache",
    "history-events",
    "history-search-events",
]


def js(value):
    return json.dumps(value, separators=(",", ":"))


def line(value):
    return js(value) + "\n"


def tool_output(index, turn, output_bytes):
    out = "running tests for session %04d turn %d\n" % (index, turn) + "".join(
        "test module_%d::case_%d ... ok (%d ms) src/parser.rs:%d\n"
        % (case, turn, case * 3 + turn, case + 10)
        for case in range(24)
    )
    if output_bytes:
        seed = "filler session %04d turn %d parser retry backoff output block\n" % (
            index,
            turn,
        )
        out += (seed * (output_bytes // len(seed) + 1))[: max(0, output_bytes - len(out))]
    return out


def write_codex(path, index, turns, output_bytes):
    parts = [
        line(
            {
                "type": "session_meta",
                "payload": {"id": f"session-{index}", "cwd": f"/code/project-{index % 12}"},
            }
        )
    ]
    for turn in range(turns):
        call = f"call-{index}-{turn}"
        ts = f"2026-01-01T00:{turn % 60:02d}:00Z"
        parts.append(
            line(
                {
                    "type": "turn_context",
                    "timestamp": ts,
                    "payload": {"turn_id": f"turn-{turn}", "cwd": "/code"},
                }
            )
        )
        prompt = (
            f"Turn {turn}: please add retry backoff to the client for session "
            f"{index:04} and explain why"
        )
        parts.append(
            line(
                {
                    "type": "response_item",
                    "timestamp": ts,
                    "payload": {
                        "type": "message",
                        "role": "user",
                        "content": [{"type": "input_text", "text": prompt}],
                    },
                }
            )
        )
        thought = f"**Planning** I should inspect the request path and the retry loop in turn {turn}."
        parts.append(
            line(
                {
                    "type": "response_item",
                    "timestamp": ts,
                    "payload": {
                        "type": "reasoning",
                        "summary": [{"type": "summary_text", "text": thought}],
                    },
                }
            )
        )
        arguments = json.dumps(
            {"cmd": f"cargo test -p client retry_{turn}"}, separators=(",", ":")
        )
        parts.append(
            line(
                {
                    "type": "response_item",
                    "timestamp": ts,
                    "payload": {
                        "type": "function_call",
                        "name": "exec_command",
                        "arguments": arguments,
                        "call_id": call,
                    },
                }
            )
        )
        parts.append(
            line(
                {
                    "type": "response_item",
                    "timestamp": ts,
                    "payload": {
                        "type": "function_call_output",
                        "call_id": call,
                        "output": tool_output(index, turn, output_bytes),
                    },
                }
            )
        )
        parts.append(
            line(
                {
                    "type": "event_msg",
                    "timestamp": ts,
                    "payload": {
                        "type": "token_count",
                        "info": {"total_token_usage": {"total_tokens": (turn + 1) * 1000}},
                    },
                }
            )
        )
        answer = (
            f"Done with turn {turn} of session {index:04} handled. I changed "
            "`src/client.rs` so requests back off exponentially with jitter, and the tests pass."
        )
        parts.append(
            line(
                {
                    "type": "response_item",
                    "timestamp": ts,
                    "payload": {
                        "type": "message",
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": answer}],
                    },
                }
            )
        )
    path.write_text("".join(parts))


def write_claude(path, index, turns, output_bytes):
    parts = []
    for turn in range(turns):
        ts = f"2026-01-01T01:{turn % 60:02d}:00Z"
        prompt = f"Turn {turn}: why does parser.rs reject the input in session {index:04}?"
        parts.append(
            line(
                {
                    "type": "user",
                    "timestamp": ts,
                    "cwd": "/code/project",
                    "isSidechain": False,
                    "isMeta": False,
                    "message": {"role": "user", "content": prompt},
                }
            )
        )
        answer = f"Checking the tokenizer for turn {turn}; the parser drops trailing commas."
        parts.append(
            line(
                {
                    "type": "assistant",
                    "timestamp": ts,
                    "message": {
                        "id": f"msg-{index}-{turn}",
                        "role": "assistant",
                        "usage": {"input_tokens": 700, "output_tokens": 120},
                        "content": [
                            {"type": "thinking", "thinking": "Look at the lexer first."},
                            {"type": "text", "text": answer},
                            {
                                "type": "tool_use",
                                "id": f"t{turn}",
                                "name": "Bash",
                                "input": {"command": "cargo test parser"},
                            },
                        ],
                    },
                }
            )
        )
        parts.append(
            line(
                {
                    "type": "user",
                    "timestamp": ts,
                    "message": {
                        "role": "user",
                        "content": [
                            {
                                "type": "tool_result",
                                "tool_use_id": f"t{turn}",
                                "content": tool_output(index, turn, output_bytes),
                            }
                        ],
                    },
                }
            )
        )
    path.write_text("".join(parts))


def generate(root, sessions, turns, output_bytes):
    shutil.rmtree(root, ignore_errors=True)
    codex_day = root / "accounts/codex-main/sessions/2026/01/01"
    claude_project = root / "accounts/claude-main/projects/project"
    codex_day.mkdir(parents=True)
    claude_project.mkdir(parents=True)
    for index in range(sessions):
        write_codex(
            codex_day / f"rollout-2026-01-01T00-00-00-{index:05}.jsonl",
            index,
            turns,
            output_bytes,
        )
        write_claude(claude_project / f"session-{index:05}.jsonl", index, turns, output_bytes)
    session_index = root / "accounts/codex-main/session_index.jsonl"
    session_index.write_text(
        "".join(
            js({"id": f"session-{index}", "thread_name": f"Retry backoff session {index}"})
            + "\n"
            for index in range(sessions)
        )
    )
    os.utime(session_index, (1767225600, 1767225600))
    for index in range(sessions):
        stamp = 1767225600 + index
        os.utime(
            codex_day / f"rollout-2026-01-01T00-00-00-{index:05}.jsonl",
            (stamp, stamp),
        )
        os.utime(claude_project / f"session-{index:05}.jsonl", (stamp, stamp))


def truncate_final_newlines(home):
    originals = []
    for path in sorted(home.rglob("*.jsonl")):
        stat = path.stat()
        with path.open("r+b") as handle:
            handle.seek(-1, 2)
            final_byte = handle.read(1)
            originals.append((path, stat.st_size, stat.st_mtime_ns, final_byte))
            if final_byte == b"\n":
                handle.truncate(stat.st_size - 1)
        stamp = 1767225600 + 2500 + len(originals)
        os.utime(path, (stamp, stamp))
    return originals


def append_benchmark_turn(home, sessions, leading_newline=False):
    originals = []
    codex_day = home / "accounts/codex-main/sessions/2026/01/01"
    claude_project = home / "accounts/claude-main/projects/project"
    for index in range(sessions):
        codex = codex_day / f"rollout-2026-01-01T00-00-00-{index:05}.jsonl"
        claude = claude_project / f"session-{index:05}.jsonl"
        for path in (codex, claude):
            stat = path.stat()
            originals.append((path, stat.st_size, stat.st_mtime_ns))
        ts = "2026-01-01T02:00:00Z"
        with codex.open("a") as handle:
            if leading_newline:
                handle.write("\n")
            handle.write(line({
                "type": "response_item",
                "timestamp": ts,
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "Please close out the release checklist"}],
                },
            }))
            handle.write(line({
                "type": "response_item",
                "timestamp": ts,
                "payload": {
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": "Release checklist closed without parser changes."}],
                },
            }))
        with claude.open("a") as handle:
            if leading_newline:
                handle.write("\n")
            handle.write(line({
                "type": "user",
                "timestamp": ts,
                "cwd": "/code/project",
                "isSidechain": False,
                "isMeta": False,
                "message": {"role": "user", "content": "Please close out the release checklist"},
            }))
            handle.write(line({
                "type": "assistant",
                "timestamp": ts,
                "message": {
                    "id": f"append-{index}",
                    "role": "assistant",
                    "usage": {"input_tokens": 20, "output_tokens": 8},
                    "content": [{"type": "text", "text": "Release checklist closed without tokenizer changes."}],
                },
            }))
        stamp = 1767225600 + index + 5000
        os.utime(codex, (stamp, stamp))
        os.utime(claude, (stamp, stamp))
    return originals


def restore_appended_files(originals):
    for path, size, mtime_ns in originals:
        with path.open("r+b") as handle:
            handle.truncate(size)
        os.utime(path, ns=(mtime_ns, mtime_ns))


def restore_truncated_files(originals):
    for path, size, mtime_ns, final_byte in originals:
        with path.open("r+b") as handle:
            handle.truncate(size)
            if final_byte:
                handle.seek(size - 1)
                handle.write(final_byte)
        os.utime(path, ns=(mtime_ns, mtime_ns))


def fixture_state(root):
    return [
        (str(path.relative_to(root)), path.stat().st_size, path.stat().st_mtime_ns)
        for path in sorted(item for item in root.rglob("*") if item.is_file())
        if not any(part in DERIVED for part in path.parts)
    ]


def fixture_manifest(root):
    digest = hashlib.sha256()
    files = 0
    bytes_total = 0
    for path in sorted(item for item in root.rglob("*") if item.is_file()):
        if any(part in DERIVED for part in path.parts):
            continue
        data = path.read_bytes()
        digest.update(str(path.relative_to(root)).encode() + b"\0" + data + b"\0")
        files += 1
        bytes_total += len(data)
    return {"files": files, "bytes": bytes_total, "sha256": digest.hexdigest()}


def clear_derived(home):
    for name in DERIVED:
        shutil.rmtree(home / name, ignore_errors=True)


def parse_duration(text):
    try:
        return float(text)
    except ValueError:
        return float(text.replace(",", "."))


def output_hash(data):
    # Session rows are a set: historical versions did not define ordering for equal
    # timestamps, so compare canonical row contents rather than incidental row order.
    lines = data.splitlines(keepends=True)
    if lines and all(line.lstrip().startswith(b"{") for line in lines):
        data = b"".join(sorted(lines))
    return hashlib.sha256(data).hexdigest()


def tree_hash(root):
    digest = hashlib.sha256()
    for path in sorted(item for item in root.rglob("*") if item.is_file()):
        digest.update(str(path.relative_to(root)).encode() + b"\0" + path.read_bytes() + b"\0")
    return digest.hexdigest()


def run(binary, home, args):
    stderr = home.parent / "benchmark.stderr"
    command = ["/usr/bin/time"]
    if platform.system() == "Darwin":
        command.append("-l")
    elif platform.system() == "Linux":
        command.extend(["-f", "elapsed=%e maxrss_kb=%M"])
    command.extend([str(binary), "--home", str(home)] + args)
    with stderr.open("wb") as errors:
        start = time.perf_counter()
        proc = subprocess.run(command, stdout=subprocess.PIPE, stderr=errors)
        wall = time.perf_counter() - start
    text = stderr.read_text(errors="replace")
    maxrss = 0
    peak_footprint = 0
    real = None
    if platform.system() == "Darwin":
        for line in text.splitlines():
            parts = line.split()
            if len(parts) >= 2 and parts[1] == "real":
                real = parse_duration(parts[0])
            if "maximum resident set size" in line:
                maxrss = int(parts[0]) // 1024
            elif "peak memory footprint" in line:
                peak_footprint = int(parts[0]) // 1024
    else:
        values = dict(token.split("=", 1) for token in text.split() if "=" in token)
        real = parse_duration(values.get("elapsed", "nan"))
        maxrss = int(values.get("maxrss_kb", "0"))
    return {
        "exit": proc.returncode,
        "wall_s": wall,
        "elapsed_s": real if real is not None else wall,
        "maxrss_kb": maxrss,
        "peak_footprint_kb": peak_footprint,
        "stdout": proc.stdout,
    }


def sequence(binary, home, export_dir, sessions):
    initial_state = fixture_state(home)
    rows = []

    def add(label, args, export=False):
        result = run(binary, home, args)
        if result["exit"] != 0:
            raise RuntimeError(f"{label} failed with exit {result['exit']}")
        row = {
            "label": label,
            "wall_s": result["wall_s"],
            "elapsed_s": result["elapsed_s"],
            "maxrss_kb": result["maxrss_kb"],
            "peak_footprint_kb": result["peak_footprint_kb"],
        }
        if export:
            row["output_sha256"] = tree_hash(export_dir)
        else:
            row["output_sha256"] = output_hash(result["stdout"])
        rows.append(row)

    clear_derived(home)
    add("sessions-cold", ["sessions", "--json"])
    add("sessions-warm", ["sessions", "--json"])

    clear_derived(home)
    add("search-cold-positive", ["sessions", "--json", "--search", "parser", "--jobs", "8"])
    shutil.rmtree(home / "session-search", ignore_errors=True)
    add("search-primed-novel", ["sessions", "--json", "--search", "tokenizer", "--jobs", "8"])
    add("search-repeat", ["sessions", "--json", "--search", "tokenizer", "--jobs", "8"])

    clear_derived(home)
    prime = run(binary, home, ["sessions", "--json", "--search", "parser", "--jobs", "8"])
    if prime["exit"] != 0:
        raise RuntimeError(f"search append prime failed with exit {prime['exit']}")
    appended = append_benchmark_turn(home, sessions)
    add("search-appended-repeat", ["sessions", "--json", "--search", "parser", "--jobs", "8"])
    restore_appended_files(appended)

    clear_derived(home)
    prime = run(binary, home, ["sessions", "--json", "--search", "parser", "--jobs", "8"])
    if prime["exit"] != 0:
        raise RuntimeError(f"search novel append prime failed with exit {prime['exit']}")
    appended = append_benchmark_turn(home, sessions)
    add("search-appended-novel", ["sessions", "--json", "--search", "tokenizer", "--jobs", "8"])
    add("search-appended-cross-query", ["sessions", "--json", "--search", "parser", "--jobs", "8"])
    restore_appended_files(appended)

    clear_derived(home)
    truncated = truncate_final_newlines(home)
    prime = run(binary, home, ["sessions", "--json", "--search", "parser", "--jobs", "8"])
    if prime["exit"] != 0:
        raise RuntimeError(f"unterminated append prime failed with exit {prime['exit']}")
    append_benchmark_turn(home, sessions, leading_newline=True)
    add("search-unterminated-append", ["sessions", "--json", "--search", "parser", "--jobs", "8"])
    restore_truncated_files(truncated)

    clear_derived(home)
    add("search-cold-miss", ["sessions", "--json", "--search", "zz-no-such-token", "--jobs", "8"])

    clear_derived(home)
    shutil.rmtree(export_dir, ignore_errors=True)
    add("export-cold", ["export-all", str(export_dir), "--format", "markdown", "--jobs", "8"], True)
    shutil.rmtree(export_dir, ignore_errors=True)
    add("export-warm", ["export-all", str(export_dir), "--format", "markdown", "--jobs", "8"], True)

    clear_derived(home)
    shutil.rmtree(export_dir, ignore_errors=True)
    add("export-html-cold", ["export-all", str(export_dir), "--format", "html", "--jobs", "8"], True)
    shutil.rmtree(export_dir, ignore_errors=True)
    add("export-html-warm", ["export-all", str(export_dir), "--format", "html", "--jobs", "8"], True)

    clear_derived(home)
    shutil.rmtree(export_dir, ignore_errors=True)
    add("export-jsonl-cold", ["export-all", str(export_dir), "--format", "jsonl", "--jobs", "8"], True)
    shutil.rmtree(export_dir, ignore_errors=True)
    add("export-jsonl-warm", ["export-all", str(export_dir), "--format", "jsonl", "--jobs", "8"], True)
    if fixture_state(home) != initial_state:
        raise RuntimeError("fixture files or timestamps were not restored after the benchmark sequence")
    return rows


def file_sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def median(rows, key):
    return statistics.median(row[key] for row in rows)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--work", type=Path, default=Path("/tmp/hyperlattice-cli-bench"))
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--sessions", type=int, default=96)
    parser.add_argument("--turns", type=int, default=30)
    parser.add_argument("--output-bytes", type=int, default=48 * 1024)
    parser.add_argument("--json", type=Path, help="write raw measurements to this path")
    args = parser.parse_args()
    if args.rounds < 1:
        parser.error("--rounds must be positive")

    binaries = {"baseline": args.baseline.resolve(), "candidate": args.candidate.resolve()}
    for name, binary in binaries.items():
        if not binary.exists():
            parser.error(f"{name} binary does not exist: {binary}")
    args.work.mkdir(parents=True, exist_ok=True)

    homes = {}
    for name in binaries:
        home = args.work / f"{name}-home"
        generate(home, args.sessions, args.turns, args.output_bytes)
        homes[name] = home
    manifest = fixture_manifest(homes["baseline"])
    if fixture_manifest(homes["candidate"]) != manifest:
        raise RuntimeError("generated fixtures differ between benchmark homes")

    measurements = {name: [] for name in binaries}
    for round_index in range(args.rounds):
        order = list(binaries) if round_index % 2 == 0 else list(reversed(binaries))
        for name in order:
            rows = sequence(binaries[name], homes[name], args.work / f"{name}-exports", args.sessions)
            for row in rows:
                row["round"] = round_index
            measurements[name].extend(rows)
            print(f"round {round_index + 1}/{args.rounds}: {name} complete", file=sys.stderr)

    labels = sorted({row["label"] for rows in measurements.values() for row in rows})
    summary = []
    mismatches = []
    for label in labels:
        base = [row for row in measurements["baseline"] if row["label"] == label]
        cand = [row for row in measurements["candidate"] if row["label"] == label]
        item = {
            "label": label,
            "baseline_wall_ms": median(base, "wall_s") * 1000,
            "candidate_wall_ms": median(cand, "wall_s") * 1000,
            "baseline_wall_min_ms": min(row["wall_s"] for row in base) * 1000,
            "baseline_wall_max_ms": max(row["wall_s"] for row in base) * 1000,
            "candidate_wall_min_ms": min(row["wall_s"] for row in cand) * 1000,
            "candidate_wall_max_ms": max(row["wall_s"] for row in cand) * 1000,
            "wall_speedup": median(base, "wall_s") / median(cand, "wall_s"),
            "baseline_maxrss_kb": median(base, "maxrss_kb"),
            "candidate_maxrss_kb": median(cand, "maxrss_kb"),
            "peak_rss_reduction": median(base, "maxrss_kb") / median(cand, "maxrss_kb"),
            "baseline_output_sha256": base[0]["output_sha256"],
            "candidate_output_sha256": cand[0]["output_sha256"],
        }
        item["output_match"] = (
            len({row["output_sha256"] for row in base}) == 1
            and len({row["output_sha256"] for row in cand}) == 1
            and item["baseline_output_sha256"] == item["candidate_output_sha256"]
        )
        if not item["output_match"]:
            mismatches.append(label)
        summary.append(item)

    report = {
        "manifest": manifest,
        "binaries": {
            name: {"path": str(path), "sha256": file_sha256(path)}
            for name, path in binaries.items()
        },
        "machine": {
            "platform": platform.platform(),
            "python": platform.python_version(),
            "cores": os.cpu_count(),
            "loadavg_end": list(os.getloadavg()) if hasattr(os, "getloadavg") else None,
        },
        "settings": {
            "rounds": args.rounds,
            "sessions": args.sessions,
            "turns": args.turns,
            "output_bytes": args.output_bytes,
            "jobs": 8,
        },
        "summary": summary,
        "measurements": measurements,
    }
    if args.json:
        args.json.write_text(json.dumps(report, indent=2))

    print(f"fixture: {manifest['files']} files, {manifest['bytes']} bytes, sha256 {manifest['sha256']}")
    print("label | baseline ms | candidate ms | speedup | baseline RSS KiB | candidate RSS KiB | RSS reduction | output")
    print("--- | ---: | ---: | ---: | ---: | ---: | ---: | ---")
    for item in summary:
        print(
            f"{item['label']} | {item['baseline_wall_ms']:.1f} | {item['candidate_wall_ms']:.1f} | "
            f"{item['wall_speedup']:.2f}x | {item['baseline_maxrss_kb']:.0f} | "
            f"{item['candidate_maxrss_kb']:.0f} | {item['peak_rss_reduction']:.2f}x | "
            + ("match" if item["output_match"] else "MISMATCH")
        )
    if mismatches:
        raise RuntimeError("output mismatches: " + ", ".join(mismatches))


if __name__ == "__main__":
    main()

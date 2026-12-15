#!/usr/bin/env python3
"""Compare exact history-search iterations across two benchmark harness binaries.

Both binaries must support the harness fixture arguments. Fixture generation is harness-only
instrumentation and is outside the measured baseline/candidate processes.
"""
import argparse, json, statistics, subprocess, tempfile, time
from pathlib import Path

SCENARIOS = {
    "everyday-single": ["--sessions", "64", "--events", "64", "--event-bytes", "1024", "--iterations", "50", "--query", "alpha"],
    "everyday-adjacent-multi": ["--sessions", "64", "--events", "64", "--event-bytes", "1024", "--iterations", "50", "--query", "alpha omega"],
    "stress-adjacent-multi": ["--sessions", "64", "--events", "128", "--event-bytes", "4096", "--iterations", "20", "--query", "alpha omega"],
    "stress-miss-multi": ["--sessions", "64", "--events", "128", "--event-bytes", "4096", "--iterations", "20", "--query", "alpha zzzmissing"],
    "stress-quoted-phrase": ["--sessions", "64", "--events", "128", "--event-bytes", "4096", "--iterations", "20", "--query", "\"alpha omega\""],
    "stress-scattered-multi": ["--sessions", "64", "--events", "128", "--event-bytes", "4096", "--iterations", "20", "--scattered", "--query", "alpha omega"],
    "stress-short-miss": ["--sessions", "64", "--events", "128", "--event-bytes", "4096", "--iterations", "20", "--query", "zz"],
    "stress-late-unique-hit": ["--sessions", "64", "--events", "128", "--event-bytes", "4096", "--iterations", "20", "--query", "127"],
    "stress-incremental-append": ["--sessions", "64", "--events", "64", "--event-bytes", "4096", "--iterations", "20", "--query", "alpha zzzmissing", "--append-events", "8"],
    "stress-incremental-append-hit": ["--sessions", "64", "--events", "64", "--event-bytes", "4096", "--iterations", "20", "--query", "alpha omega", "--append-events", "8"],
    "stress-incremental-append-unique-hit": ["--sessions", "64", "--events", "64", "--event-bytes", "4096", "--iterations", "20", "--query", "append0007", "--append-events", "8"],
    "stress-varied-hit": ["--sessions", "64", "--events", "64", "--event-bytes", "8192", "--iterations", "20", "--query", "alpha omega", "--varied"],
    "stress-varied-miss": ["--sessions", "64", "--events", "64", "--event-bytes", "8192", "--iterations", "20", "--query", "alpha zzzmissing", "--varied"],
    "stress-varied-common-miss": ["--sessions", "64", "--events", "64", "--event-bytes", "8192", "--iterations", "20", "--query", "alpha missing", "--varied"],
    "stress-large-hit": ["--sessions", "128", "--events", "128", "--event-bytes", "32768", "--iterations", "5", "--query", "alpha omega"],
    "stress-large-miss": ["--sessions", "128", "--events", "128", "--event-bytes", "32768", "--iterations", "5", "--query", "alpha zzzmissing"],
    "stress-tail-missing-trigram": ["--sessions", "128", "--events", "128", "--event-bytes", "32768", "--iterations", "5", "--query", "filleril", "--append-events", "1"],
}

def prepare_fixture(binary, scenario, root):
    args = SCENARIOS[scenario]
    root.mkdir(parents=True)
    proc = subprocess.run(
        [str(binary), *args, "--fixture-root", str(root), "--write-fixture-only"],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"{scenario} fixture generation failed: {proc.stderr}")


def run(binary, scenario, home, fixture_root):
    args = [*SCENARIOS[scenario], "--fixture-root", str(fixture_root)]
    stderr = home / "time.txt"
    with stderr.open("w") as errors:
        start = time.perf_counter()
        proc = subprocess.run(["/usr/bin/time", "-f", "elapsed=%e maxrss_kb=%M", str(binary), *args], text=True, stdout=subprocess.PIPE, stderr=errors)
    wall = time.perf_counter() - start
    values = dict(token.split("=", 1) for token in stderr.read_text().split() if "=" in token)
    if proc.returncode != 0:
        raise RuntimeError(f"{scenario} failed: {proc.stderr}")
    fields = dict(token.split("=", 1) for token in proc.stdout.split() if "=" in token)
    return {
        "wall_s": wall,
        "maxrss_kb": int(values.get("maxrss_kb", "0")),
        "median_ms": float(fields["median_ms"]),
        "spread_ms": float(fields["spread_ms"]),
        "append_refresh_ms": float(fields.get("append_refresh_ms", "0")),
        "hits": int(fields["hits"]),
        "hit_hash": fields["hit_hash"].strip('"'),
        "snippet_hash": fields["snippet_hash"].strip('"'),
    }

def med(rows, key):
    return statistics.median(row[key] for row in rows)

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--json", type=Path)
    parser.add_argument("--scenarios", nargs="+", choices=sorted(SCENARIOS))
    args = parser.parse_args()
    scenarios = args.scenarios or list(SCENARIOS)
    rows = {"baseline": [], "candidate": []}
    with tempfile.TemporaryDirectory(prefix="hyperlattice-search-bench-") as tmp:
        work = Path(tmp)
        fixture_roots = {}
        for scenario in scenarios:
            root = work / "fixtures" / scenario
            prepare_fixture(args.baseline.resolve(), scenario, root)
            fixture_roots[scenario] = root
        for round_index in range(args.rounds):
            order = ["baseline", "candidate"] if round_index % 2 == 0 else ["candidate", "baseline"]
            for side in order:
                binary = args.baseline if side == "baseline" else args.candidate
                for scenario in scenarios:
                    row = run(binary.resolve(), scenario, work, fixture_roots[scenario])
                    row.update(side=side, scenario=scenario, round=round_index)
                    rows[side].append(row)
        summary = []
        for scenario in scenarios:
            base = [row for row in rows["baseline"] if row["scenario"] == scenario]
            cand = [row for row in rows["candidate"] if row["scenario"] == scenario]
            baseline_append_ms = med(base, "append_refresh_ms")
            candidate_append_ms = med(cand, "append_refresh_ms")
            item = {
                "scenario": scenario,
                "baseline_median_ms": med(base, "median_ms"),
                "candidate_median_ms": med(cand, "median_ms"),
                "search_speedup": med(base, "median_ms") / med(cand, "median_ms"),
                "baseline_wall_ms": med(base, "wall_s") * 1000,
                "candidate_wall_ms": med(cand, "wall_s") * 1000,
                "wall_speedup": med(base, "wall_s") / med(cand, "wall_s"),
                "baseline_maxrss_kb": med(base, "maxrss_kb"),
                "candidate_maxrss_kb": med(cand, "maxrss_kb"),
                "peak_rss_reduction": med(base, "maxrss_kb") / med(cand, "maxrss_kb"),
                "baseline_append_ms": baseline_append_ms,
                "candidate_append_ms": candidate_append_ms,
                "append_speedup": baseline_append_ms / candidate_append_ms if candidate_append_ms else None,
                "baseline_median_spread_ms": med(base, "spread_ms"),
                "candidate_median_spread_ms": med(cand, "spread_ms"),
                "baseline_wall_round_spread_ms": (max(row["wall_s"] for row in base) - min(row["wall_s"] for row in base)) * 1000,
                "candidate_wall_round_spread_ms": (max(row["wall_s"] for row in cand) - min(row["wall_s"] for row in cand)) * 1000,
                "output_match": all(row["hit_hash"] == cand[0]["hit_hash"] and row["snippet_hash"] == cand[0]["snippet_hash"] for row in base) and all(row["hit_hash"] == base[0]["hit_hash"] and row["snippet_hash"] == base[0]["snippet_hash"] for row in cand),
            }
            summary.append(item)
        report = {"settings": {"rounds": args.rounds, "scenarios": scenarios, "fixture_generation": "shared files generated once per scenario outside the measured processes"}, "summary": summary, "rows": rows}
        text = json.dumps(report, indent=2)
        if args.json:
            args.json.write_text(text + "\n")
        print(text)

if __name__ == "__main__":
    main()

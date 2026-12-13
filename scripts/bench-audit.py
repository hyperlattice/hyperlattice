"""Compare release artifacts on isolated fixtures. Windows x64, CPython 3.11+."""
import argparse
import csv
import ctypes
import hashlib
import json
from pathlib import Path
import random
import runpy
import sqlite3
import statistics
import subprocess
import sys
import tempfile
import time

FIXTURE = runpy.run_path(str(Path(__file__).with_name("bench-cli.py")))


def run(command):
    start = time.perf_counter_ns()
    with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
        try:
            out, err = child.communicate(timeout=120)
        except subprocess.TimeoutExpired:
            child.kill()
            child.communicate()
            raise
        elapsed = time.perf_counter_ns() - start
        if child.returncode:
            raise RuntimeError(f"{command} failed: {err.decode(errors='replace')}")
        # Query the kernel's high-water mark through the still-open process handle.
        handle = ctypes.c_void_p(int(child._handle))
        memory = (ctypes.c_size_t * 9)()  # two DWORDs followed by eight SIZE_Ts
        io = (ctypes.c_uint64 * 6)()
        times = [ctypes.c_uint64() for _ in range(4)]
        if not ctypes.windll.kernel32.GetProcessTimes(handle, *map(ctypes.byref, times)):
            raise ctypes.WinError()
        if not ctypes.windll.psapi.GetProcessMemoryInfo(
            handle, ctypes.byref(memory), ctypes.sizeof(memory)
        ) or not ctypes.windll.kernel32.GetProcessIoCounters(handle, ctypes.byref(io)):
            raise ctypes.WinError()
        assert memory[1] > 0
        return out, dict(wall_ns=elapsed, cpu_ns=(times[2].value + times[3].value) * 100,
                         peak_bytes=memory[1], reads=io[0], read_bytes=io[3])


def cases(directory, home, side):
    for name in ("stderr", "capture", "resync", "markdown", "zen"):
        out, row = run([directory / f"bench-{side}.exe", name])
        fields = dict(field.split("=") for field in out.decode().split())
        yield name, dict(row, ns=int(fields["ns"]), hash=fields["hash"], size=int(fields["bytes"]))
    out, row = run([directory / f"sidebar-{side}.exe", "40"])
    fields = dict(field.split("=") for field in out.decode().splitlines()[-1].split())
    yield "sidebar", dict(row, ns=round(float(fields["avg_ms"]) * 1e6),
                          hash=fields["output_hash"], size=int(fields["iterations"]))
    yield from cli_cases(directory / f"{side}.exe", home)


def clear_derived(home):
    FIXTURE["clear_derived"](home)
    assert all(not (home / name).exists() for name in FIXTURE["DERIVED"])


def cli_cases(binary, home):
    cli = [binary, "--data-dir", home, "--config-dir", home]
    yield "worker-status", worker_status(cli, home)
    offset = 0
    for name, scope, count in WATCH_SIZES:
        out, row = run(cli + watch(scope) + ["--key-prefix", "build/", "--after", "0"])
        data = [json.loads(line) for line in out.splitlines()]
        assert len(data) == count
        assert [item["subject"] for item in data] == [f"build/{i:05}" for i in range(count)]
        assert [item["sequence"] for item in data] == list(range(offset + 1, offset + count + 1))
        offset += count
        yield name, dict(row, ns=row["wall_ns"], hash=hashlib.sha256(out).hexdigest(), size=len(out))
    snippets = SEARCH + ["--snippets", "--limit", "3"]
    for name, args, count in [
        ("caught-up", watch(RUN) + ["--key-prefix", "build/", "--after", str(KEYS)], 0),
        ("sparse", watch(RUN) + ["--key-prefix", "build/00000", "--after", "0"], 1),
        ("sessions-cold", ["sessions", "--json"], 96),
        ("sessions", ["sessions", "--json"], 96),
        ("snippets-cold", snippets, 3),
        ("snippets", snippets, 3),
        ("search-miss", ["sessions", "--json", "--search", "zz-no-such-token", "--jobs", "8"], 0),
    ]:
        if name.endswith("-cold") or name == "search-miss":
            clear_derived(home)
        out, row = run(cli + args)
        data = [json.loads(line) for line in out.splitlines()]
        assert len(data) == count, (name, len(data), count)
        if name.startswith("snippets"):
            assert all("parser" in item["snippet"].lower() for item in data)
        yield name, dict(row, ns=row["wall_ns"], hash=hashlib.sha256(out).hexdigest(), size=len(out))
    clear_derived(home)
    for name in ("export-cold", "export"):
        with tempfile.TemporaryDirectory(dir=home.parent) as tmp:
            output = Path(tmp)
            _, row = run(cli + ["export-all", output, "--format", "jsonl", "--jobs", "8"])
            files = list(output.rglob("*.jsonl"))
            assert len(files) == 96 and all(p.stat().st_size for p in files)
            yield name, dict(row, ns=row["wall_ns"], hash=FIXTURE["tree_hash"](output),
                             size=sum(p.stat().st_size for p in files))


def allocation_cases(directory, side, expected):
    out, _ = run([directory / f"alloc-{side}.exe", "--nocapture", "--test-threads=1"])
    found = set()
    for line in out.decode().splitlines():
        if "case=" in line:
            case, *fields = line.split("case=")[1].split()
            counts = dict(field.split("=") for field in fields)
        elif line.startswith("ns="):
            result = dict(field.split("=") for field in line.split())
            assert (int(result["bytes"]), result["hash"]) == expected[case]
            yield dict(case=case, **counts)
            found.add(case)
    assert found == {"stderr", "capture", "resync", "markdown", "zen"}


def seed_worker(cli, home):
    # Register a worker without a prompt. No provider process is launched.
    run(cli + ["orchestrate", "init", "--name", "audit"])
    out, _ = run(cli + ["orchestrate", "spawn", "checker", "--run", "audit", "--json"])
    worker = json.loads(out)
    stderr = home / "worker.log"
    with stderr.open("wb") as log:
        for _ in range(32):
            log.write(b"x" * 2**20)
        log.write(b"\nworker failed\n")
    worker["process"] = dict(
        pid=0, turn=1, started_at=worker["created_at"], stdout=str(home / "empty.log"),
        stderr=str(stderr), program="fixture", args=[]
    )
    worker["turn"] = 1
    worker["status"] = "failed"
    worker["output"]["result_success"] = False
    (home / "checker.json").write_text(json.dumps(worker), encoding="utf8")


def worker_status(cli, home):
    # Restore the same unread log and terminal worker state before every poll.
    initial = (home / "checker.json").read_bytes()
    worker = json.loads(initial)
    path = home / "orchestrator" / worker["run"] / "workers" / (worker["id"] + ".json")
    path.write_bytes(initial)
    out, row = run(cli + ["orchestrate", "status", "checker", "--run", "audit"])
    saved = json.loads(path.read_bytes())
    assert b"error\tworker failed" in out and saved["status"] == "failed"
    assert saved["output"]["stderr_offset"] == (home / "worker.log").stat().st_size
    return dict(row, ns=row["wall_ns"], hash=hashlib.sha256(out).hexdigest(), size=len(out))


RUN = "00000000-0000-0000-0000-000000000123"
KEYS = 5000
WATCH_SIZES = [
    ("watch", RUN, KEYS),
    ("watch-1k", "00000000-0000-0000-0000-000000000124", 1000),
    ("watch-10k", "00000000-0000-0000-0000-000000000125", 10000),
]
SEARCH = ["sessions", "--json", "--search", "parser", "--jobs", "8"]


def watch(scope):
    return ["context", "watch", "--run", scope, "--once", "--json"]


def check_filters(binary, home):
    """Check ordering and counts against an independent in-memory model."""
    cli = [binary, "--data-dir", home, "--config-dir", home] + watch(RUN)

    def query(args):
        out, _ = run(cli + args)
        return [json.loads(line) for line in out.splitlines()]

    assert not query([])
    groups = {"a/": 99, "b/": 100, "c/": 101, "d/": 260, "汉/": 12, "\U0010ffff": 104, "e/": 2}
    rng = random.Random(216)
    keys = [prefix + str(i) for prefix, n in groups.items() for i in range(n)]
    events = keys + rng.choices(keys, k=800)
    rng.shuffle(events)
    seed_events(home, [(RUN, events)])
    filters = [([prefix], [], 0) for prefix in groups] + [
        (["b/", "b/1", "b/1", "c/"], ["b/20", "e/0", "e/0"], 97),
        (["a/", "汉/", "d/"], ["c/11", "none"], 901),
        (["absent"], ["b/1", "b/1", "b/11"], 2),
        (["b/", "c/"], [], 2**64 - 1),
        ([""], ["b/1"], 100),
        ([], ["a/1", "a/2", "a/1"], 100),
    ]
    for prefixes, exact, after in filters:
        opts = ["--after", str(after)]
        for prefix in prefixes:
            opts.extend(["--key-prefix", prefix])
        for key in exact:
            opts.extend(["--key", key])
        rows = [(i, k) for i, k in enumerate(events, 1)
                if i > after and (k.startswith(tuple(prefixes)) or k in exact)]
        latest = {k: i for i, k in rows}
        for flags, expected in [([], rows), (["--coalesce"], sorted((i, k) for k, i in latest.items()))]:
            actual = [(r["sequence"], r["subject"]) for r in query(opts + flags)]
            assert actual == expected, (opts, flags)
            assert query(opts + flags + ["--count"]) == [{"count": len(expected)}], (opts, flags)
    print(f"{len(filters) * 4} ordered watch and count checks passed")


def setup(binary, home):
    FIXTURE["generate"](home, 48, 24, 16384)
    cli = [binary, "--data-dir", home, "--config-dir", home]
    seed_worker(cli, home)
    run(cli + watch(RUN))
    seed_events(home, [(scope, (f"build/{i:05}" for i in range(count)))
                       for _, scope, count in WATCH_SIZES])


def seed_events(home, scopes):
    db = sqlite3.connect(home / "context.sqlite3")
    with db:
        db.executemany(
            "INSERT INTO context_events(scope,kind,key,worker,updated_at) VALUES (?,'entry',?,NULL,?)",
            ((f"run:{scope}", key, i) for scope, keys in scopes for i, key in enumerate(keys)),
        )
        db.execute("INSERT INTO context_latest_events "
                   "SELECT scope,kind,key,'',MAX(id) FROM context_events GROUP BY scope,kind,key")
    db.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("artifacts", type=Path)
    parser.add_argument("csv", type=Path)
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--baseline-only", action="store_true")
    parser.add_argument("--allocations", type=Path, help="write a separate instrumented CSV")
    args = parser.parse_args()
    if sys.platform != "win32" or ctypes.sizeof(ctypes.c_size_t) != 8 or args.rounds < 1:
        parser.error("requires positive rounds on Windows x64")
    if not __debug__:
        parser.error("output checks require Python assertions")
    sides = ["before"] if args.baseline_only else ["before", "after"]
    if not args.baseline_only:
        with tempfile.TemporaryDirectory() as root:
            check_filters(args.artifacts / "after.exe", Path(root))
    samples = {}
    expected = {}
    with tempfile.TemporaryDirectory() as root, args.csv.open("w", newline="") as output:
        home = Path(root) / "fixture"
        setup(args.artifacts / "before.exe", home)
        writer = csv.DictWriter(output, fieldnames=[
            "round", "side", "case", "ns", "wall_ns", "cpu_ns", "peak_bytes", "reads", "read_bytes", "size", "hash"
        ])
        writer.writeheader()
        for index in range(args.rounds):
            for side in sides if index % 2 == 0 else reversed(sides):
                for name, row in cases(args.artifacts, home, side):
                    identity = row["size"], row["hash"]
                    if expected.setdefault(name, identity) != identity:
                        raise ValueError(f"{name} output mismatch: {expected[name]} vs {identity}")
                    writer.writerow(dict(row, round=index, side=side, case=name))
                    samples.setdefault((name, side), []).append(row)
                    output.flush()
    if args.allocations:
        with args.allocations.open("w", newline="") as output:
            writer = csv.DictWriter(output, fieldnames=[
                "round", "side", "case", "allocations", "reallocations", "allocated_bytes", "freed_bytes"
            ])
            writer.writeheader()
            for index in range(args.rounds):
                for side in sides if index % 2 == 0 else reversed(sides):
                    for row in allocation_cases(args.artifacts, side, expected):
                        writer.writerow(dict(row, round=index, side=side))
    for case, rows in samples.items():
        print(*case, end=" ")
        for field, unit in [("ns", 1e6), ("peak_bytes", 2**20)]:
            values = [row[field] / unit for row in rows]
            print(f"{statistics.median(values):.3f} [{min(values):.3f}, {max(values):.3f}]", end=" ")
        print()


if __name__ == "__main__":
    main()

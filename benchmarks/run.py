"""Phase 6 paired trials. See README.md for the local adapter protocol."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import platform
import random
import subprocess
import sys
import tempfile
import time
import uuid

from report import report

ROOT = Path(__file__).resolve().parent
ARMS = ("independent", "loop", "solo")
HEADER = "Edit only subject.py. Preserve existing behavior. Leave edits on disk without committing."
GIT_ENV = {
    **{k: v for k, v in os.environ.items() if not k.startswith("GIT_")},
    "GIT_CONFIG_NOSYSTEM": "1",
    "GIT_CONFIG_GLOBAL": os.devnull,
    "GIT_AUTHOR_NAME": "Benchmark",
    "GIT_AUTHOR_EMAIL": "benchmark@example.invalid",
    "GIT_COMMITTER_NAME": "Benchmark",
    "GIT_COMMITTER_EMAIL": "benchmark@example.invalid",
    "GIT_AUTHOR_DATE": "2020-01-01T00:00:00Z",
    "GIT_COMMITTER_DATE": "2020-01-01T00:00:00Z",
}


def git(repo, *args, check=True):
    return subprocess.run(
        ["git", "-c", "core.autocrlf=false", *args], cwd=repo, env=GIT_ENV,
        capture_output=True, check=check, timeout=30,
    )


def save(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n", encoding="utf-8")


def agent(args, repo, request):
    proc = subprocess.run(
        args.adapter, cwd=repo, input=json.dumps(request).encode(),
        capture_output=True, timeout=args.timeout, check=True,
    )
    data = json.loads(proc.stdout)
    if data["model"] != args.model or data["loop"] is not request["loop"]:
        raise ValueError("adapter model or loop mismatch")
    tokens = {k: data["tokens"][k] for k in ("agent", "loop", "search")}
    if any(type(n) is not int or n < 0 for n in tokens.values()):
        raise ValueError("invalid token counts")
    warnings = data["warnings"]
    if not isinstance(warnings, list):
        raise ValueError("missing warning list")
    for warning in warnings:
        if type(warning["mattered"]) is not bool or not warning["evidence"].strip():
            raise ValueError("invalid warning assessment")
    if not request["loop"] and (warnings or tokens["loop"] or tokens["search"]):
        raise ValueError("loop activity in control")
    return {"worker": request["worker"], "tokens": tokens, "warnings": warnings}


def score(source, test):
    # Each suite gets a clean copy. Keep the test and interpreter flags outside Git.
    with tempfile.TemporaryDirectory() as folder:
        (Path(folder) / "subject.py").write_bytes(source)
        code = "import sys; sys.path.insert(0, '.')\n" + test.read_text(encoding="utf-8")
        try:
            result = subprocess.run(
                [sys.executable, "-I", "-B", "-c", code], cwd=folder,
                capture_output=True, timeout=10,
            )
        except subprocess.TimeoutExpired:
            return "timeout"
        return "pass" if result.returncode == 0 else "fail"


def trial(args, row, fixture, prompts, root, artifacts):
    repo = root / "base"
    repo.mkdir()
    git(repo, "init", "-b", "main")
    source = repo / "subject.py"
    source.write_bytes((fixture / source.name).read_bytes().replace(b"\r\n", b"\n"))
    git(repo, "add", source.name)
    git(repo, "commit", "-m", "fixture")
    row["base"] = git(repo, "rev-parse", "HEAD").stdout.decode().strip()
    solo = row["arm"] == "solo"
    workers = {"both": prompts} if solo else {"a": prompts[:1], "b": prompts[1:]}
    requests = {}
    for worker, tasks in workers.items():
        git(repo, "worktree", "add", "-b", worker, str(root / worker), "main")
        requests[worker] = {
            "trial": row["id"], "worker": worker, "model": args.model,
            "seed": row["seed"], "loop": row["arm"] == "loop",
            "prompt": "\n\n".join([HEADER, *tasks]),
        }
    save(artifacts / "requests.json", requests)
    started = time.monotonic()
    with ThreadPoolExecutor(max_workers=len(workers)) as pool:
        jobs = [pool.submit(agent, args, root / w, requests[w]) for w in workers]
        row["agents"] = [job.result() for job in jobs]
    row["agent_seconds"] = time.monotonic() - started
    for worker in workers:
        tree = root / worker
        if git(tree, "rev-parse", "HEAD").stdout.decode().strip() != row["base"]:
            raise ValueError("adapter committed edits")
        edited = tree / source.name
        if edited.is_symlink() or not edited.is_file():
            raise ValueError("expected regular subject.py")
        (artifacts / f"{worker}.py").write_bytes(edited.read_bytes())
        git(tree, "add", source.name)
        git(tree, "commit", "--allow-empty", "-m", worker, "--", source.name)
    git(repo, "merge", "--ff-only", next(iter(workers)))
    row["conflict"] = False
    if not solo:
        merge = git(repo, "merge", "--no-edit", "--no-ff", "b", check=False)
        if merge.returncode:
            if not git(repo, "ls-files", "-u").stdout:
                merge.check_returncode()
            row["conflict"] = True
    merged = source.read_bytes()
    (artifacts / "merged.py").write_bytes(merged)
    row["tests"] = {
        key: "blocked" if row["conflict"] else score(merged, fixture / f"{key}.py")
        for key in ("a", "b", "both")
    }
    row["seconds"] = time.monotonic() - started


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model", required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--repeats", type=int, default=5)
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--timeout", type=int, default=900)
    parser.add_argument("--adapter", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if not args.adapter or args.repeats < 3 or args.timeout < 1:
        parser.error("provide >=3 repeats, positive timeout and --adapter COMMAND last")
    tasks = json.loads((ROOT / "tasks.json").read_text(encoding="utf-8"))
    rng = random.Random(args.seed)
    schedule = []
    for repeat in range(args.repeats):
        for pair in tasks:
            seed = rng.randrange(2**31)
            for arm in rng.sample(ARMS, len(ARMS)):
                schedule.append(dict(pair=pair, repeat=repeat, arm=arm, seed=seed))
    run = uuid.uuid4().hex
    args.out.mkdir(parents=True, exist_ok=False)
    inputs = [ROOT / name for name in ("tasks.json", "run.py", "report.py")]
    inputs.extend(sorted((ROOT / "fixtures").glob("*/*.py")))
    save(args.out / "manifest.json", {
        "run": run, "model": args.model, "seed": args.seed, "schedule": schedule,
        "adapter": args.adapter, "timeout": args.timeout, "python": sys.version,
        "platform": platform.platform(), "git": git(ROOT, "--version").stdout.decode().strip(),
        "sha256": {p.relative_to(ROOT).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest()
                   for p in inputs},
    })
    failed = False
    with (args.out / "trials.jsonl").open("x", encoding="utf-8") as stream:
        for index, entry in enumerate(schedule):
            row = dict(entry, id=f"{run}-{index}")
            artifacts = args.out / str(index)
            artifacts.mkdir()
            try:
                with tempfile.TemporaryDirectory() as folder:
                    trial(args, row, ROOT / "fixtures" / row["pair"],
                          tasks[row["pair"]], Path(folder), artifacts)
            except Exception as error:
                failed = True
                row["error"] = type(error).__name__ + ": " + str(error)
            print(json.dumps(row), file=stream, flush=True)
    report(args.out)
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())

"""Rebuild a Markdown report from a complete or interrupted run."""

import json
from pathlib import Path
from statistics import mean
import sys


def passed(row):
    return sum(row["tests"][key] == "pass" for key in ("a", "b"))


def integrated(row):
    return all(value == "pass" for value in row["tests"].values())


def summary(label, rows):
    agents = [agent for row in rows for agent in row["agents"]]
    warnings = [w for agent in agents for w in agent["warnings"]]
    counts = [sum(agent["tokens"][key] for agent in agents)
              for key in ("agent", "loop", "search")]
    n = len(rows)
    if not n:
        return f"| {label} | 0 | — | — | — | — | — | — | — | — | — | — |"
    return (
        f"| {label} | {n} | {sum(map(passed, rows))}/{2*n} | "
        f"{sum(map(integrated, rows))}/{n} | {sum(r['conflict'] for r in rows)} | "
        f"{mean(r['seconds'] for r in rows):.2f} | {sum(counts)} | "
        f"{counts[0]} | {counts[1]} | {counts[2]} | "
        f"{len(warnings)} | {sum(w['mattered'] for w in warnings)} |"
    )


def report(folder):
    manifest = json.loads((folder / "manifest.json").read_text(encoding="utf-8"))
    schedule = manifest["schedule"]
    rows = [json.loads(line) for line in
            (folder / "trials.jsonl").read_text(encoding="utf-8").splitlines()]
    if len(rows) > len(schedule):
        raise ValueError("extra rows")
    blocks = {}
    errors = []
    for index, expected in enumerate(schedule):
        key = (expected["pair"], expected["repeat"])
        block = blocks.setdefault(key, {})
        if index >= len(rows):
            continue
        row = rows[index]
        if row["id"] != f"{manifest['run']}-{index}" or any(
            row[k] != v for k, v in expected.items()
        ):
            raise ValueError(f"schedule mismatch at row {index}")
        if "error" in row:
            errors.append(index)
        else:
            block[row["arm"]] = row
    complete = {key: b for key, b in blocks.items() if len(b) == 3}
    lines = [
        "# Hyperlattice loop benchmark", "",
        f"Model `{manifest['model']}` · seed {manifest['seed']} · run `{manifest['run']}`",
        "", f"Included {len(complete)}/{len(blocks)} matched blocks. "
        f"{len(errors)} adapter or harness errors and {len(schedule)-len(rows)} missing trials.",
        "",
    ]
    if errors:
        lines += ["Failed trial indices " + ", ".join(map(str, errors)), ""]
    if len(complete) != len(blocks):
        lines += ["**Incomplete run.** Excluded all arms of each incomplete block.", ""]
    lines += [
        "Feature passes count A and B separately. Integrated passes require all three suites. "
        "Conflicts score zero. Seconds are means per trial. Other counts are totals.", "",
        "| Pair / arm | Trials | Features | Integrated | Conflicts | Seconds | Tokens | Agent | Loop | Search | Warnings | Mattered |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    contrasts = []
    for pair in [*sorted({key[0] for key in blocks}), "overall"]:
        selected = [b for (name, _), b in complete.items() if pair in (name, "overall")]
        for arm in ("independent", "loop", "solo"):
            lines.append(summary(f"{pair} / {arm}", [b[arm] for b in selected]))
        if selected:
            for baseline in ("independent", "solo"):
                deltas = [passed(b["loop"]) - passed(b[baseline]) for b in selected]
                contrasts.append(
                    f"| {pair} | {baseline} | {50*mean(deltas):+.2f} | "
                    f"{sum(d > 0 for d in deltas)} | {deltas.count(0)} | "
                    f"{sum(d < 0 for d in deltas)} |"
                )
    lines += [
        "", "## Loop minus control", "",
        "Differences are in percentage points of feature pass rate. "
        "Wins, ties and losses compare feature counts within each matched block.", "",
        "| Pair | Control | Difference (pp) | Wins | Ties | Losses |",
        "|---|---|---:|---:|---:|---:|", *contrasts, "",
        "These comparisons describe this workload. Repeated seeds on two fixtures "
        "cannot establish a general advantage. Warning impact is adapter-assessed.", "",
    ]
    (folder / "report.md").write_text("\n".join(lines), encoding="utf-8")


if __name__ == "__main__":
    report(Path(sys.argv[1]))

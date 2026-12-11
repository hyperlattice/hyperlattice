#!/usr/bin/env python3
"""Report GitHub download counts for Hyperlattice release archives."""

import argparse
from html import escape
import json
import re
import subprocess


ARCHIVE = re.compile(r"hyperlattice-([a-z0-9_]+(?:-[a-z0-9_]+){2,})\.(?:tar\.gz|zip)")


def release_downloads(pages):
    rows = []
    for page in pages:
        for release in page:
            if release["draft"]:
                continue
            for asset in release["assets"]:
                archive = ARCHIVE.fullmatch(asset["name"])
                if archive and asset["state"] == "uploaded":
                    rows.append(
                        {
                            "tag": release["tag_name"],
                            "target": archive[1],
                            "downloads": asset["download_count"],
                        }
                    )
    return rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", default="hyperlattice/hyperlattice", help="GitHub OWNER/REPO")
    parser.add_argument("--json", action="store_true", help="Print machine-readable JSON")
    args = parser.parse_args()
    if not re.fullmatch(r"[a-zA-Z0-9-]+/[a-zA-Z0-9_.-]+", args.repo):
        parser.error("--repo must be in OWNER/REPO form")

    endpoint = f"repos/{args.repo}/releases?per_page=100"
    try:
        response = subprocess.run(
            ["gh", "api", "--paginate", "--slurp", endpoint],
            check=True,
            stdout=subprocess.PIPE,
            encoding="utf-8",
        )
    except FileNotFoundError:
        parser.exit(1, "GitHub CLI (gh) is required to read release download counts.\n")
    except subprocess.CalledProcessError as error:
        parser.exit(error.returncode, f"Could not read GitHub releases for {args.repo}.\n")

    rows = release_downloads(json.loads(response.stdout))
    total = sum(row["downloads"] for row in rows)
    if args.json:
        report = {"repository": args.repo, "total_downloads": total, "assets": rows}
        print(json.dumps(report, indent=2))
        return

    print(f"## Release archive downloads for {args.repo}\n")
    print(f"**Total downloads** {total:,}\n")
    if not rows:
        print("No release archives found.")
        return

    print("| Release | Target | Downloads |")
    print("| --- | --- | ---: |")
    for row in rows:
        tag = escape(row["tag"]).replace("|", "&#124;")
        print(f"| <code>{tag}</code> | `{row['target']}` | {row['downloads']:,} |")


if __name__ == "__main__":
    main()

import type { FileDiff, Hunk } from "./protocol";

function range(start: number, lines: number) {
  return lines === 1 ? `${start}` : `${start},${lines}`;
}

/** The hunks as the body of a unified diff. */
export function hunksToPatch(hunks: readonly Hunk[]): string {
  return hunks
    .map(
      (hunk) =>
        `@@ -${range(hunk.old_start, hunk.old_lines)} +${range(hunk.new_start, hunk.new_lines)} @@\n${hunk.lines.map((line) => `${line}\n`).join("")}`,
    )
    .join("");
}

export type Stat = { additions: number; deletions: number };

export function countLines(hunks: readonly Hunk[]): Stat {
  let additions = 0;
  let deletions = 0;
  for (const { lines } of hunks) {
    for (const line of lines) {
      if (line.startsWith("+")) additions += 1;
      else if (line.startsWith("-")) deletions += 1;
    }
  }
  return { additions, deletions };
}

export function statOf({ body }: FileDiff): Stat {
  return "hunks" in body ? countLines(body.hunks) : { additions: 0, deletions: 0 };
}

/** One file as Git prints it. */
export function filePatch({ path, kind, body }: FileDiff): string {
  const old = kind === "added" ? "/dev/null" : `a/${path}`;
  const next = kind === "deleted" ? "/dev/null" : `b/${path}`;
  const mode =
    kind === "added"
      ? "new file mode 100644\n"
      : kind === "deleted"
        ? "deleted file mode 100644\n"
        : "";
  const head = `diff --git a/${path} b/${path}\n${mode}`;
  if ("opaque" in body) return `${head}Binary files ${old} and ${next} differ\n`;
  if (body.hunks.length === 0) return head;
  return `${head}--- ${old}\n+++ ${next}\n${hunksToPatch(body.hunks)}`;
}

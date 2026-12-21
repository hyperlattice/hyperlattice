import type { Author, Body, Thread, ThreadId, Tool, Worktree } from "./protocol";

export const TOOL_NAMES = {
  t3_code: "T3 Code",
  claude_code: "Claude Code",
  codex: "Codex",
  cursor: "Cursor",
  devin: "Devin",
} satisfies Record<Tool, string>;

export function ago(at: string, now: number) {
  const seconds = Math.max(0, Math.round((now - Date.parse(at)) / 1000));
  if (seconds < 60) return "now";
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)}h`;
  return `${Math.floor(seconds / 86400)}d`;
}

const clock = new Intl.DateTimeFormat(undefined, { timeStyle: "medium" });

export function timeOf(at: string) {
  return clock.format(new Date(at));
}

export function worktreeName(tree: Worktree) {
  return tree.branch ? `${tree.repo.name} (${tree.branch})` : tree.repo.name;
}

export function authorName(author: Author, threads: ReadonlyMap<ThreadId, Thread>) {
  if (author.kind === "unknown") return "Unknown author";
  const thread = threads.get(author.thread);
  const name = thread ? `${TOOL_NAMES[thread.tool]}: ${thread.title}` : "Another thread";
  return author.certainty === "certain" ? name : `Probably ${name}`;
}

export function countLines(body: Body) {
  let added = 0;
  let removed = 0;
  if ("hunks" in body) {
    for (const line of body.hunks.flatMap((hunk) => hunk.lines)) {
      if (line.startsWith("+")) added++;
      else if (line.startsWith("-")) removed++;
    }
  }
  return { added, removed };
}

export function opaqueReason(body: Body) {
  if ("hunks" in body) return null;
  return body.opaque === "binary"
    ? "This is a binary file, so there are no lines to show."
    : "This change is too large to show.";
}

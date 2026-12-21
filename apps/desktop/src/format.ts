import type { Author, Body, Thread, ThreadId, ThreadState, Tool, Worktree } from "./protocol";

export const TOOL_NAMES = {
  t3_code: "T3 Code",
  claude_code: "Claude Code",
  codex: "Codex",
  cursor: "Cursor",
  pi: "Pi",
  devin: "Devin",
} satisfies Record<Tool, string>;

export function ago(at: string, now: number) {
  const seconds = Math.max(0, Math.round((now - Date.parse(at)) / 1000));
  if (seconds < 60) return "now";
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)}h`;
  return `${Math.floor(seconds / 86400)}d`;
}

const relative = new Intl.RelativeTimeFormat("en");

/** Such as "5 minutes ago" or "in 2 hours", for use in a sentence. */
export function distance(at: string, now: number) {
  const seconds = (Date.parse(at) - now) / 1000;
  const size = Math.abs(seconds);
  if (size < 60) return seconds > 0 ? "in less than a minute" : "just now";
  if (size < 3600) return relative.format(Math.trunc(seconds / 60), "minute");
  if (size < 86400) return relative.format(Math.trunc(seconds / 3600), "hour");
  return relative.format(Math.trunc(seconds / 86400), "day");
}

const clock = new Intl.DateTimeFormat(undefined, { timeStyle: "medium" });

export function timeOf(at: string) {
  return clock.format(new Date(at));
}

export function worktreeName(tree: Worktree) {
  return tree.branch ? `${tree.repo.name} (${tree.branch})` : tree.repo.name;
}

/** `person` is who a teammate's thread waits for. */
export function stateName(state: ThreadState, person: string | null) {
  switch (state) {
    case "working":
      return "Working";
    case "blocked":
      return person === null ? "Needs you" : `Waiting for ${person}`;
    case "idle":
      return "Idle";
    default: {
      const _exhaustive: never = state;
      return _exhaustive;
    }
  }
}

export function threadLabel({ tool, title }: Thread) {
  return `${TOOL_NAMES[tool]}: ${title}`;
}

export function authorName(author: Author, threads: ReadonlyMap<ThreadId, Thread>) {
  if (author.kind === "unknown") return "Unknown author";
  const thread = threads.get(author.thread);
  const name = thread ? threadLabel(thread) : "Another thread";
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

import type { ThreadStructure } from "@t3tools/client-runtime/state/models";
import type { EnvironmentThreadShell } from "@t3tools/client-runtime/state/shell";
import { isThreadWorking } from "@t3tools/client-runtime/state/thread-inbox";
import type { OrchestrationV2Checkpoint } from "@t3tools/contracts";

/** Enough to find one that the timeline shows. */
const MAX_PLACES = 50;
const MAX_ASKED = 300;

type Projection = Pick<ThreadStructure, "messages" | "runs" | "runtimeRequests">;
type Message = Projection["messages"][number];

export type Summary = {
  /** Everyone else who wrote, in the order they did. */
  writers: string[];
  finished: number;
  failed: number;
  /** Whether those are all of them. A long thread opens with only its last turns. */
  counted: boolean;
  /** Whether any turn ended, even if someone stopped it. Only then can files have changed. */
  ended: boolean;
  /** Whether something happened that you did not do yourself. */
  news: boolean;
  /** Who wrote the first message that is loaded. `null` if an agent did. */
  starter: string | null;
  asked: string | null;
  /** Whether you ever wrote here. */
  yours: boolean;
  /** When you last wrote, and when anyone or an agent did. `-Infinity` if never. */
  lastOwn: number;
  newest: number;
  /** Rows of the timeline where the news starts, best first. Each message may be in either row. */
  places: string[][];
};

/** `host` is whose thread it is, or `null` if it is yours. See `useWriter`. */
function writerOf(message: Message, me: string | null, host: string | null) {
  if (message.role !== "user" || message.scheduledTaskId || message.notification) return null;
  const sender = message.context?.sender?.name;
  if (sender !== undefined) return { name: sender, you: host !== null && sender === me };
  if (message.createdBy !== "user") return null;
  return host === null ? { name: me ?? "", you: true } : { name: host, you: false };
}

/** What happened after `after`, up to when you came back. All times by the thread's own device. */
export function summarize(
  { messages, runs, runtimeRequests }: Projection,
  { after, until }: { after: number; until: number },
  me: string | null,
  host: string | null,
): Summary {
  const isNew = (time: { epochMilliseconds: number } | null) =>
    time !== null && time.epochMilliseconds > after && time.epochMilliseconds <= until;
  // This runs again with each message of an agent at work, so only the news is copied and sorted.
  const missed: Message[] = [];
  let first: Message | null = null;
  let lastOwn = -Infinity;
  let newest = -Infinity;
  for (const message of messages) {
    const time = message.createdAt.epochMilliseconds;
    newest = Math.max(newest, time);
    if (writerOf(message, me, host)?.you) lastOwn = Math.max(lastOwn, time);
    if (message.role === "user" && (!first || time < first.createdAt.epochMilliseconds)) {
      first = message;
    }
    if (isNew(message.createdAt)) missed.push(message);
  }
  missed.sort((a, b) => a.createdAt.epochMilliseconds - b.createdAt.epochMilliseconds);
  const writers = new Set<string>();
  const places: string[][] = [];
  for (const message of missed) {
    const writer = writerOf(message, me, host);
    if (writer && !writer.you) writers.add(writer.name);
    if (message.role !== "system" && places.length < MAX_PLACES) {
      // The steps of a finished turn are folded into one row.
      places.push([message.id, ...(message.runId ? [`turn-fold:${message.runId}`] : [])]);
    }
  }
  let ended = false;
  let finished = 0;
  let failed = 0;
  let counted = false;
  for (const { ordinal, completedAt, status } of runs) {
    // Turns load newest first. A turn from before the visit proves we have all the news.
    if (ordinal === 1 || (completedAt && completedAt.epochMilliseconds <= after)) counted = true;
    if (!isNew(completedAt)) continue;
    ended = true;
    if (status === "completed") finished++;
    if (status === "failed") failed++;
  }
  const asks = runtimeRequests.some(
    ({ status, createdAt }) => status === "pending" && isNew(createdAt),
  );
  return {
    writers: [...writers],
    finished,
    failed,
    counted,
    ended,
    news: writers.size > 0 || finished > 0 || failed > 0 || asks,
    starter: (first && writerOf(first, me, host)?.name) ?? null,
    asked: first?.text.trim().slice(0, MAX_ASKED) || null,
    yours: lastOwn > -Infinity,
    lastOwn,
    newest,
    places,
  };
}

/** The files of the turns that ended after `after`, newest first. An undone turn has none. */
export function filesSince(
  checkpoints: readonly Pick<OrchestrationV2Checkpoint, "capturedAt" | "files" | "status">[],
  after: number,
  limit: number,
) {
  const recent = checkpoints
    .filter(({ capturedAt, status }) => status !== "stale" && capturedAt.epochMilliseconds > after)
    .sort((a, b) => b.capturedAt.epochMilliseconds - a.capturedAt.epochMilliseconds);
  const seen = new Set<string>();
  const paths: string[] = [];
  for (const { files } of recent) {
    for (const { path } of files) {
      if (paths.length < limit && !seen.has(path)) paths.push(path);
      seen.add(path);
    }
  }
  return { paths, count: seen.size };
}

/** What the thread does now, or whom it waits for. */
export function stateNow(
  shell: Parameters<typeof isThreadWorking>[0] &
    Pick<EnvironmentThreadShell, "hasActionableProposedPlan" | "latestRun">,
): string {
  if (shell.hasPendingApprovals || shell.pendingSubagentRequest === "approval") {
    return "Waiting for an approval";
  }
  if (shell.hasPendingUserInput || shell.pendingSubagentRequest === "user_input") {
    return "Waiting for an answer";
  }
  if (isThreadWorking(shell)) return "Working now";
  if (shell.hasActionableProposedPlan) return "Waiting for a decision on its plan";
  if (shell.latestRun?.status === "failed") return "Stopped by an error";
  return "Waiting for the next message";
}

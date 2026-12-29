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
  /** Whether something happened that you did not do yourself. */
  news: boolean;
  /** Who wrote the first message. `null` if an agent did. */
  starter: string | null;
  asked: string | null;
  /** Whether you ever wrote here. */
  yours: boolean;
  lastOwn: string | null;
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
  const sorted = messages.toSorted(
    (a, b) => a.createdAt.epochMilliseconds - b.createdAt.epochMilliseconds,
  );
  const writers = new Set<string>();
  const places: string[][] = [];
  let lastOwn: string | null = null;
  for (const message of sorted) {
    const writer = writerOf(message, me, host);
    if (writer?.you) lastOwn = message.id;
    if (!isNew(message.createdAt)) continue;
    if (writer && !writer.you) writers.add(writer.name);
    if (message.role !== "system" && places.length < MAX_PLACES) {
      // The steps of a finished turn are folded into one row.
      places.push([message.id, ...(message.runId ? [`turn-fold:${message.runId}`] : [])]);
    }
  }
  const ended = runs.filter((run) => isNew(run.completedAt));
  const finished = ended.filter(({ status }) => status === "completed").length;
  const failed = ended.filter(({ status }) => status === "failed").length;
  const asks = runtimeRequests.some(
    ({ status, createdAt }) => status === "pending" && isNew(createdAt),
  );
  const first = sorted.find(({ role }) => role === "user");
  return {
    writers: [...writers],
    finished,
    failed,
    news: writers.size > 0 || finished > 0 || failed > 0 || asks,
    starter: (first && writerOf(first, me, host)?.name) ?? null,
    asked: first?.text.trim().slice(0, MAX_ASKED) || null,
    yours: lastOwn !== null,
    lastOwn,
    places,
  };
}

/** The files of the turns that ended after `after`, newest first. */
export function filesSince(
  checkpoints: readonly Pick<OrchestrationV2Checkpoint, "capturedAt" | "files">[],
  after: number,
): string[] {
  const paths = checkpoints
    .filter(({ capturedAt }) => capturedAt.epochMilliseconds > after)
    .toSorted((a, b) => b.capturedAt.epochMilliseconds - a.capturedAt.epochMilliseconds)
    .flatMap(({ files }) => files.map(({ path }) => path));
  return [...new Set(paths)];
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

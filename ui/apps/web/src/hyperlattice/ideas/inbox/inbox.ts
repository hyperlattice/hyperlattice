import type { EnvironmentThreadShell } from "@t3tools/client-runtime/state/shell";
import { isThreadWorking } from "@t3tools/client-runtime/state/thread-inbox";
import { canSnooze, effectiveSnoozed } from "@t3tools/client-runtime/state/thread-settled";
import {
  resolveSettledThreadTimestamp,
  toSortableTimestamp,
} from "@t3tools/client-runtime/state/thread-sort";
import {
  type ThreadListStatusInput,
  hasUnseenCompletion,
  resolveThreadListStatus,
  resolveThreadRequest,
} from "@t3tools/client-runtime/state/thread-status";
import * as DateTime from "effect/DateTime";

/** Where a thread sits in the inbox. `other` is still running, idle, or put away. */
export type InboxBucket = InboxSection | "other";

export const INBOX_SECTIONS = ["needs-input", "to-review", "later", "done"] as const;
export type InboxSection = (typeof INBOX_SECTIONS)[number];

export const INBOX_SECTION_LABEL: Record<InboxSection, string> = {
  "needs-input": "Needs input",
  "to-review": "To review",
  later: "Later",
  done: "Done",
};

/** Fields the inbox reads. Full shells fit; tests can pass a smaller fake. */
export type InboxThreadInput = Pick<
  EnvironmentThreadShell,
  | "hasPendingApprovals"
  | "hasPendingUserInput"
  | "runtime"
  | "latestRun"
> &
  Partial<
    Pick<
      EnvironmentThreadShell,
      | "environmentId"
      | "id"
      | "title"
      | "projectId"
      | "pendingSubagentRequest"
      | "pendingUserInputAt"
      | "latestUserMessageAt"
      | "snoozedAt"
      | "snoozedUntil"
      | "pendingGuestMessageCount"
      | "blockedOnThreadWait"
      | "connectionPhase"
      | "remoteWorking"
      | "pendingBackgroundTasks"
      | "source"
      | "lastVisitedAt"
      | "hasActionableProposedPlan"
      | "interactionMode"
      | "archivedAt"
      | "deletedAt"
      | "settledAt"
      | "updatedAt"
      | "lineage"
    >
  >;

export type InboxGroups<T extends InboxThreadInput = InboxThreadInput> = {
  "needs-input": T[];
  "to-review": T[];
  later: T[];
  done: T[];
  other: T[];
};

const FINISHED_RUN = new Set(["completed", "failed", "interrupted", "cancelled", "rolled_back"]);

function putAway(thread: InboxThreadInput): boolean {
  if (thread.archivedAt != null || thread.deletedAt != null) return true;
  const parent = thread.lineage?.parentThreadId;
  return parent != null && parent !== "";
}

function finishedRun(thread: InboxThreadInput): boolean {
  const run = thread.latestRun;
  if (run == null || run.completedAt == null) return false;
  return FINISHED_RUN.has(run.status);
}

function atMs(thread: InboxThreadInput): number {
  const stamp = thread.latestRun?.completedAt ?? thread.settledAt ?? thread.updatedAt ?? "";
  const ms = Date.parse(stamp);
  return Number.isNaN(ms) ? 0 : ms;
}

function inboxStatusInput(thread: InboxThreadInput): ThreadListStatusInput {
  return {
    hasPendingApprovals: thread.hasPendingApprovals,
    hasPendingUserInput: thread.hasPendingUserInput,
    pendingSubagentRequest: thread.pendingSubagentRequest ?? null,
    pendingGuestMessageCount: thread.pendingGuestMessageCount ?? 0,
    runtime: thread.runtime,
    blockedOnThreadWait: thread.blockedOnThreadWait === true,
    connectionPhase: thread.connectionPhase ?? "connected",
    remoteWorking: thread.remoteWorking === true,
    ...(thread.pendingBackgroundTasks
      ? { pendingBackgroundTasks: thread.pendingBackgroundTasks }
      : {}),
    ...(thread.source ? { source: thread.source } : {}),
  };
}

/**
 * Questions, approvals, and guest requests wait in Needs input. Unseen finished
 * work is To review. Settled or visited finished work is Done.
 */
export function classifyInboxThread(
  thread: InboxThreadInput,
  now = new Date().toISOString(),
): InboxBucket {
  if (putAway(thread) || effectiveSnoozed(thread, { now })) return "other";
  const statusInput = inboxStatusInput(thread);
  if (resolveThreadRequest(statusInput) !== null) return "needs-input";

  const status = resolveThreadListStatus(statusInput);
  // Sidebar treats idle as still working (`isThreadWorking`), so those stay out.
  if (
    isThreadWorking({
      hasActionableProposedPlan: thread.hasActionableProposedPlan ?? false,
      hasPendingApprovals: thread.hasPendingApprovals,
      hasPendingUserInput: thread.hasPendingUserInput,
      pendingSubagentRequest: thread.pendingSubagentRequest ?? null,
      pendingGuestMessageCount: thread.pendingGuestMessageCount ?? 0,
      interactionMode: thread.interactionMode ?? "default",
      latestRun: thread.latestRun,
      runtime: thread.runtime,
      remoteWorking: thread.remoteWorking === true,
    }) ||
    status === "working" ||
    status === "preparing"
  ) {
    return "other";
  }

  if (thread.settledAt != null && atMs(thread) <= Date.parse(thread.settledAt)) return "done";
  if (hasUnseenCompletion(thread)) return "to-review";
  if (finishedRun(thread) || thread.settledAt != null) return "done";
  return "other";
}

export type InboxSort = "newest" | "oldest";

const REQUEST_LABEL = {
  approval: "Approval",
  input: "Question",
  request: "Guest",
  action: "Action",
};

function inboxAttention(thread: InboxThreadInput) {
  const request = resolveThreadRequest(inboxStatusInput(thread));
  let reason: string;
  let since: string | null | undefined;
  if (!request) {
    const completed = thread.latestRun?.completedAt;
    reason = completed ? (thread.latestRun?.status === "failed" ? "Failed" : "Finished") : "Done";
    since =
      completed ??
      resolveSettledThreadTimestamp({
        settledAt: thread.settledAt ?? null,
        latestUserMessageAt: thread.latestUserMessageAt ?? null,
        latestRun: thread.latestRun,
        // Handle the update fallback below so it always carries the Updated label.
        updatedAt: "",
      });
  } else {
    reason = REQUEST_LABEL[request];
    const pending = thread.source?.pendingRuntimeRequest;
    if (
      pending &&
      ((request === "approval" &&
        thread.hasPendingApprovals &&
        pending.kind !== "user_input" &&
        pending.kind !== "auth_refresh") ||
        (request === "input" && pending.kind === "user_input"))
    ) {
      since = DateTime.formatIso(pending.createdAt);
    } else if (
      request === "action" ||
      (request === "input" &&
        thread.hasPendingUserInput &&
        !thread.pendingBackgroundTasks?.some((task) => task.needsUserAction))
    ) {
      // The shell merges question and background action times into pendingUserInputAt.
      since = thread.pendingUserInputAt;
    }
  }

  const eventTime = toSortableTimestamp(since ?? undefined);
  if (eventTime !== null && since) {
    return { reason, timestamp: since, updated: false, time: eventTime };
  }
  const time = toSortableTimestamp(thread.updatedAt);
  return { reason, timestamp: time === null ? null : thread.updatedAt, updated: true, time };
}

export type InboxAttention = ReturnType<typeof inboxAttention>;

export function sortedInboxEntries<T extends InboxThreadInput>(
  threads: readonly T[],
  order: InboxSort = "newest",
) {
  const direction = order === "newest" ? -1 : 1;
  return threads
    .map((thread) => ({ thread, attention: inboxAttention(thread) }))
    .sort(({ attention: a }, { attention: b }) => {
      if (a.time === b.time) return 0;
      if (a.time === null) return 1;
      if (b.time === null) return -1;
      return direction * (a.time - b.time);
    });
}

export function sortedInboxThreads<T extends InboxThreadInput>(
  threads: readonly T[],
  order: InboxSort = "newest",
): T[] {
  return sortedInboxEntries(threads, order).map(({ thread }) => thread);
}

export function entryKey(thread: { environmentId?: string; id?: string }) {
  return JSON.stringify([thread.environmentId, thread.id]);
}

// Native snooze is thread-wide. Later applies only to this question or completion.
export function entryVersion(thread: InboxThreadInput, now = new Date().toISOString()) {
  // Native eligibility excludes approvals, subagent requests and waiting guests.
  if (
    !thread.environmentId ||
    !thread.id ||
    !canSnooze(thread, { now }) ||
    effectiveSnoozed(thread, { now })
  ) {
    return null;
  }
  const request = thread.source?.pendingRuntimeRequest;
  if (thread.hasPendingUserInput && !request?.id && !thread.pendingUserInputAt) return null;
  // The newest timestamp alone misses a second wait with the same or an older stamp.
  const waits = (thread.pendingBackgroundTasks ?? []).filter((task) => task.needsUserAction);
  if (waits.some((task) => !task.needsUserActionAt)) return null;
  return JSON.stringify([
    thread.latestRun?.runId,
    thread.latestRun?.completedAt,
    thread.hasPendingUserInput,
    request?.id,
    thread.pendingUserInputAt,
    thread.snoozedAt,
    ...waits.map((task) => JSON.stringify([task.taskId, task.needsUserActionAt])).sort(),
  ]);
}

/** Partition once for the badge and list, without sorting a closed inbox. */
export function partitionInboxThreads<T extends InboxThreadInput>(
  threads: readonly T[],
  later: Readonly<Record<string, string>> = {},
  now = new Date().toISOString(),
): InboxGroups<T> {
  const hasLater = Object.keys(later).length > 0;
  const groups: InboxGroups<T> = {
    "needs-input": [],
    "to-review": [],
    later: [],
    done: [],
    other: [],
  };
  for (const thread of threads) {
    const bucket = classifyInboxThread(thread, now);
    if (hasLater && (bucket === "needs-input" || bucket === "to-review")) {
      const saved = later[entryKey(thread)];
      if (saved && saved === entryVersion(thread, now)) {
        groups.later.push(thread);
        continue;
      }
    }
    groups[bucket].push(thread);
  }
  return groups;
}

export function groupInboxThreads<T extends InboxThreadInput>(
  threads: readonly T[],
): InboxGroups<T> {
  const groups = partitionInboxThreads(threads);
  for (const section of INBOX_SECTIONS) {
    groups[section] = sortedInboxThreads(groups[section]);
  }
  return groups;
}

/** Threads that wait for you: questions first, then finished work to review. */
export function inboxThreads<T extends InboxThreadInput>(threads: readonly T[]): T[] {
  const groups = groupInboxThreads(threads);
  return [...groups["needs-input"], ...groups["to-review"], ...groups.done];
}

/** Sidebar badge: needs-input plus to-review. Done does not count. */
export function inboxWaitingCount(
  threads: readonly InboxThreadInput[],
  later?: Readonly<Record<string, string>>,
): number {
  const groups = partitionInboxThreads(threads, later);
  return groups["needs-input"].length + groups["to-review"].length;
}

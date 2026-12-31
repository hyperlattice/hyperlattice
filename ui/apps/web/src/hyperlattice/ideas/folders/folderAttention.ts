/** A closed virtual folder still reports when a contained thread needs the user. */

import { effectiveSnoozed, hasUnseenRunFailure } from "@t3tools/client-runtime/state/thread-settled";
import {
  hasUnseenCompletion,
  resolveThreadRequest,
  type ThreadListRowStatusInput,
} from "@t3tools/client-runtime/state/thread-status";

import { entryKey, entryVersion, type InboxThreadInput } from "../inbox/inbox";
import { readLater } from "../inbox/laterStorage";
import { projectKey } from "../persist";
import type { Folder } from "./folders";

/** Fields a sidebar thread already carries for needs-you checks. */
export type AttentionThread = {
  readonly id: string;
  readonly archivedAt?: string | null | undefined;
  readonly deletedAt?: string | null | undefined;
  readonly environmentId: string;
  readonly projectId: string;
  readonly title: string;
  readonly hasPendingApprovals?: boolean | undefined;
  readonly hasPendingUserInput?: boolean | undefined;
  readonly pendingUserInputAt?: string | null;
  readonly latestUserMessageAt?: string | null;
  readonly snoozedAt?: string | null;
  readonly snoozedUntil?: string | null;
  readonly settledAt?: string | null;
  readonly pendingGuestMessageCount?: number | undefined;
  readonly pendingSubagentRequest?: "approval" | "user_input" | null | undefined;
  readonly pendingBackgroundTasks?:
    | ReadonlyArray<{
        readonly needsUserAction?: boolean | undefined;
        readonly needsUserActionAt?: string | undefined;
        readonly taskId?: string;
      }>
    | undefined;
  readonly latestRun?: {
    readonly runId?: string | null;
    readonly status?: string | undefined;
    readonly completedAt?: string | null | undefined;
    readonly startedAt?: string | null | undefined;
    readonly requestedAt?: string | null | undefined;
  } | null;
  readonly lastVisitedAt?: string | null | undefined;
  readonly runtime?:
    | { readonly status?: string | undefined; readonly lastErrorClass?: string | null | undefined }
    | null;
  readonly source?: {
    readonly latestRunQuiet?: boolean | undefined;
    readonly pendingRuntimeRequest?:
      | { readonly kind?: string; readonly id?: string }
      | null
      | undefined;
  } | null;
};

function asStatusInput(thread: AttentionThread): ThreadListRowStatusInput {
  return {
    hasPendingApprovals: thread.hasPendingApprovals === true,
    hasPendingUserInput: thread.hasPendingUserInput === true,
    pendingSubagentRequest: thread.pendingSubagentRequest ?? null,
    pendingGuestMessageCount: thread.pendingGuestMessageCount ?? 0,
    runtime: (thread.runtime ?? null) as ThreadListRowStatusInput["runtime"],
    blockedOnThreadWait: false,
    connectionPhase: "connected",
    remoteWorking: false,
    latestRun: (thread.latestRun ?? null) as ThreadListRowStatusInput["latestRun"],
    lastVisitedAt: thread.lastVisitedAt ?? null,
    pendingBackgroundTasks: (thread.pendingBackgroundTasks ??
      []) as ThreadListRowStatusInput["pendingBackgroundTasks"],
    source: (thread.source ?? {}) as ThreadListRowStatusInput["source"],
  };
}

/** Approvals, questions, guest messages, an unseen failure, or an unseen completion. */
export function threadNeedsYou(thread: AttentionThread): boolean {
  return needsAttention(thread, readLater(), new Date().toISOString());
}

function needsAttention(
  thread: AttentionThread,
  later: Readonly<Record<string, string>>,
  now: string,
): boolean {
  if (thread.archivedAt != null || thread.deletedAt != null) return false;
  const input = asStatusInput(thread);
  const saved = later[entryKey(thread)];
  const request = resolveThreadRequest(input);
  // A runtime failure without a failed run is independent of an older completion.
  const runtimeFailure = input.runtime?.status === "failed" && input.latestRun?.status !== "failed";
  if (thread.snoozedUntil || saved) {
    const shell = { ...thread, ...input } as InboxThreadInput;
    if (effectiveSnoozed(shell, { now })) return false;
    if (!runtimeFailure && saved && saved === entryVersion(shell, now)) return false;
  }
  if (request !== null || runtimeFailure) return true;
  const completedAt = thread.latestRun?.completedAt;
  if (thread.settledAt && completedAt && Date.parse(completedAt) <= Date.parse(thread.settledAt)) {
    return false;
  }
  return hasUnseenRunFailure(input) || hasUnseenCompletion(input);
}

export function threadProjectKey(thread: Pick<AttentionThread, "environmentId" | "projectId">): string {
  return projectKey(thread.environmentId, thread.projectId);
}

export function threadsInFolder<T extends AttentionThread>(
  folder: Folder,
  threads: readonly T[],
): T[] {
  const keys = new Set(folder.projectKeys);
  return threads.filter((thread) => keys.has(threadProjectKey(thread)));
}

export function needingThreadsForFolder<T extends AttentionThread>(
  folder: Folder,
  threads: readonly T[],
): T[] {
  const later = readLater();
  const now = new Date().toISOString();
  return threadsInFolder(folder, threads).filter((thread) => needsAttention(thread, later, now));
}

/** True when any contained project has a thread that needs the user, even if the folder is closed. */
export function folderNeedsAttention(folder: Folder, threads: readonly AttentionThread[]): boolean {
  return needingThreadsForFolder(folder, threads).length > 0;
}

export type FolderTreeProject = {
  readonly key: string;
  readonly name: string;
  readonly context?: string;
  readonly label?: string;
  readonly search?: string;
};

export type FolderTreeLayout<P extends FolderTreeProject, T extends AttentionThread> = Array<
  | {
      kind: "folder";
      folder: Folder;
      projects: P[];
      needsAttention: boolean;
      needing: T[];
      threadsByProject: Map<string, T[]>;
    }
  | { kind: "unfiled"; project: P }
>;

/** Folders first, in stored order, then projects that sit in none. */
export function layoutFolderTree<P extends FolderTreeProject, T extends AttentionThread>(
  folders: readonly Folder[],
  projects: readonly P[],
  threads: readonly T[],
  attention?: {
    readonly later: Readonly<Record<string, string>>;
    readonly now: string;
  },
): FolderTreeLayout<P, T> {
  const byKey = new Map(projects.map((project) => [project.key, project]));
  type FolderRow = Extract<FolderTreeLayout<P, T>[number], { kind: "folder" }>;
  const rows: FolderTreeLayout<P, T> = [];
  const filed = new Map<string, FolderRow>();
  const threadsByProject = new Map<string, T[]>();
  for (const folder of folders) {
    const row: FolderRow = {
      kind: "folder",
      folder,
      projects: [],
      needsAttention: false,
      needing: [],
      threadsByProject,
    };
    rows.push(row);
    for (const key of folder.projectKeys) {
      const project = byKey.get(key);
      if (!project) continue;
      row.projects.push(project);
      filed.set(key, row);
    }
  }
  if (filed.size > 0) {
    const later = attention?.later ?? readLater();
    const now = attention?.now ?? new Date().toISOString();
    for (const thread of threads) {
      if (thread.archivedAt != null || thread.deletedAt != null) continue;
      const key = threadProjectKey(thread);
      const row = filed.get(key);
      if (!row) continue;
      if (needsAttention(thread, later, now)) {
        row.needsAttention = true;
        row.needing.push(thread);
      }
      if (row.folder.collapsed) continue;
      const list = threadsByProject.get(key);
      if (list) list.push(thread);
      else threadsByProject.set(key, [thread]);
    }
  }
  for (const project of projects) {
    if (!filed.has(project.key)) rows.push({ kind: "unfiled", project });
  }
  return rows;
}

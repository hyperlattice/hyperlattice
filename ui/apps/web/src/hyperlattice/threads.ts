import {
  MessageId,
  type ModelSelection,
  type OrchestrationProjectShell,
  type OrchestrationV2AppThread,
  type OrchestrationV2ProjectedTurnItem,
  type OrchestrationV2Run,
  type OrchestrationV2ThreadProjection,
  type OrchestrationV2ThreadShell,
  type OrchestrationV2TurnItem,
  type OrchestrationV2TurnItemStatus,
  PlanId,
  ProjectId,
  ProviderInstanceId,
  RunId,
  RuntimeRequestId,
  type ServerProvider,
  ProviderDriverKind,
  ThreadId as UiThreadId,
  TurnItemId,
} from "@t3tools/contracts";
import * as DateTime from "effect/DateTime";

import { type Conversation, roomOf, type Sent } from "./chats";
import { type Marks, marksOf, since } from "./marks";
import { firstMessageOf, modelOf, uiIdOf } from "./starts";
import { hunksToPatch } from "./patch";
import type {
  ChatItem,
  MachineId,
  Thread,
  ThreadId,
  Tool,
  ToolStatus,
  Turn,
  Worktree,
  WorktreeId,
} from "./protocol";

/** Stands for "whatever model the tool uses", which is all a session without a model says. */
export const UNKNOWN_MODEL = "default";

const TOOLS = {
  t3_code: { driver: "t3code", name: "T3 Code" },
  claude_code: { driver: "claudeAgent", name: "Claude Code" },
  codex: { driver: "codex", name: "Codex" },
  cursor: { driver: "cursor", name: "Cursor" },
  devin: { driver: "devin", name: "Devin" },
  pi: { driver: "pi", name: "Pi" },
} satisfies Record<Tool, { driver: string; name: string }>;

const at = (time: string) => DateTime.makeUnsafe(time);
const maybeAt = (time: string | null | undefined) => (time ? at(time) : null);

function selection(thread: Thread): ModelSelection {
  const model =
    roomOf(thread.id)?.conversation?.turns.findLast((turn) => turn.model)?.model ??
    modelOf(thread.id);
  return {
    instanceId: ProviderInstanceId.make(TOOLS[thread.agent ?? thread.tool].driver),
    model: model ?? UNKNOWN_MODEL,
  };
}

/** `claude-opus-5-6` to `Claude Opus 5.6`, `gpt-5.4` to `GPT-5.4`. */
function modelName(slug: string) {
  if (slug === UNKNOWN_MODEL) return "Default model";
  if (slug.startsWith("gpt")) return slug.replace(/^gpt/, "GPT");
  return slug
    .replace(/-\d{8}$/, "")
    .replace(/(\d)-(?=\d)/g, "$1.")
    .split("-")
    .map((word) => word.charAt(0).toUpperCase() + word.slice(1))
    .join(" ");
}

/** The tools as the app's model pickers list them. */
export function providersOf(threads: readonly Thread[], agents: readonly Tool[]): ServerProvider[] {
  const models = new Map<string, Set<string>>();
  const names = new Map<string, string>(
    Object.values(TOOLS).map(({ driver, name }) => [driver, name]),
  );
  for (const agent of agents) models.set(TOOLS[agent].driver, new Set([UNKNOWN_MODEL]));
  for (const thread of threads) {
    const { instanceId, model } = selection(thread);
    const known = models.get(instanceId) ?? new Set();
    models.set(instanceId, known.add(model));
  }
  return [...models].map(([driver, slugs]) => ({
    instanceId: ProviderInstanceId.make(driver),
    driver: ProviderDriverKind.make(driver),
    displayName: names.get(driver) ?? driver,
    enabled: true,
    installed: true,
    version: null,
    status: "ready",
    auth: { status: "authenticated" },
    checkedAt: since,
    models: [...slugs].map((slug) => ({
      slug,
      name: modelName(slug),
      isCustom: false,
      capabilities: null,
    })),
    slashCommands: [],
    skills: [],
  }));
}

export type Place = {
  project: ProjectId;
  branch: string | null;
  /** `null` in the repository's main folder. */
  worktree: string | null;
  /** The folder the thread works in. */
  folder: string;
};

const folderName = (path: string) => path.split(/[\\/]/).findLast(Boolean) ?? path;
const inside = (path: string, folder: string) =>
  path === folder || path.startsWith(`${folder}\\`) || path.startsWith(`${folder}/`);

/** A machine's repositories as projects, and where each of its threads works. */
export function layOut(
  machine: MachineId,
  threads: readonly Thread[],
  worktrees: ReadonlyMap<WorktreeId, Worktree>,
) {
  const projects = new Map<ProjectId, OrchestrationProjectShell>();
  const roots = new Map<ProjectId, string>();
  const project = (id: ProjectId, title: string, root: string, updated: string) => {
    roots.set(id, root);
    projects.set(id, {
      id,
      title,
      workspaceRoot: root,
      repositoryIdentity: null,
      defaultModelSelection: null,
      scripts: [],
      createdAt: since,
      updatedAt: updated,
    });
  };

  const repository = (tree: Worktree, updated: string) => {
    const id = ProjectId.make(tree.repo.id);
    if (projects.has(id)) return id;
    const trees = [...worktrees.values()].filter(
      (other) => other.machine === machine && other.repo.id === tree.repo.id,
    );
    const main =
      trees.find(({ branch }) => branch === "main" || branch === "master") ??
      trees.toSorted((a, b) => (a.path?.length ?? 0) - (b.path?.length ?? 0))[0];
    // Other people's paths are never sent, so a repository stands under its name.
    project(id, tree.repo.name, main?.path ?? tree.repo.name, updated);
    return id;
  };

  const places = new Map<ThreadId, Place>();
  for (const thread of threads) {
    if (thread.machine !== machine) continue;
    const { cwd } = thread;
    const own = thread.worktrees.flatMap((id) => worktrees.get(id) ?? []);
    const tree = own.find(({ path }) => path && cwd && inside(cwd, path)) ?? own[0];
    if (tree) {
      const id = repository(tree, thread.updated_at);
      const root = roots.get(id) ?? tree.repo.name;
      const folder = tree.path ?? root;
      places.set(thread.id, {
        project: id,
        branch: tree.branch,
        worktree: folder === root ? null : folder,
        folder,
      });
    } else {
      const folder = cwd ?? "Other threads";
      const id = ProjectId.make(`folder:${folder}`);
      if (!projects.has(id)) project(id, folderName(folder), folder, thread.updated_at);
      places.set(thread.id, { project: id, branch: null, worktree: null, folder });
    }
  }
  // A thread can also start where there was none before.
  for (const tree of worktrees.values()) if (tree.machine === machine) repository(tree, since);
  return { projects: [...projects.values()], places };
}

const runIdOf = (thread: ThreadId, seq: number | string) => RunId.make(`${thread}:${seq}`);

function common(thread: Thread, place: Place, marks: Marks) {
  const id = uiIdOf(thread.id);
  const modelSelection = selection(thread);
  return {
    id,
    projectId: place.project,
    title: marks.title ?? (thread.title || "Untitled thread"),
    providerInstanceId: modelSelection.instanceId,
    modelSelection,
    runtimeMode: "full-access",
    interactionMode: "default",
    branch: place.branch,
    worktreePath: place.worktree,
    activeProviderThreadId: null,
    lineage: { rootThreadId: id, parentThreadId: null, relationshipToParent: null },
    forkedFrom: null,
    createdBy: "user",
    creationSource: "provider",
    createdAt: at(thread.updated_at),
    updatedAt: at(thread.updated_at),
    archivedAt: maybeAt(marks.archivedAt),
    settledOverride: marks.settled ?? null,
    settledAt: maybeAt(marks.settledAt),
    snoozedAt: maybeAt(marks.snoozedAt),
    snoozedUntil: maybeAt(marks.snoozedUntil),
    pinnedAt: maybeAt(marks.pinnedAt),
    pinOrderKey: marks.pinOrder ?? null,
    activeOrderKey: marks.activeOrder ?? null,
    activeOrderAt: maybeAt(marks.activeOrderAt),
    ...(marks.tags && { tags: marks.tags }),
    // `null` marks a thread as unread.
    lastVisitedAt: marks.visitedAt === undefined ? at(since) : maybeAt(marks.visitedAt),
    deletedAt: null,
  } satisfies OrchestrationV2AppThread;
}

/** A thread's row in the sidebar. */
export function shellOf(thread: Thread, place: Place): OrchestrationV2ThreadShell {
  const room = roomOf(thread.id);
  const runs = room?.conversation ? runsOf(thread, room.conversation, room.sent) : [];
  const last = runs.at(-1)?.id ?? runIdOf(thread.id, "latest");
  const working = thread.state !== "idle";
  const updated = at(thread.updated_at);
  const { deletedAt, ...fields } = common(thread, place, marksOf(uiIdOf(thread.id)));
  return {
    ...fields,
    deletedAt,
    latestRunId: last,
    latestRunRequestedAt: runs.at(-1)?.requestedAt ?? updated,
    latestRunStartedAt: runs.at(-1)?.startedAt ?? updated,
    latestRunCompletedAt: working ? null : updated,
    activeRunId: working ? last : null,
    ...(working && {
      activityRunStartedAt: runs.at(-1)?.startedAt ?? updated,
      activityRunStatus: thread.state === "blocked" ? "waiting" : "running",
    }),
    status:
      thread.state === "working" ? "running" : thread.state === "blocked" ? "waiting" : "completed",
    pendingRuntimeRequest:
      thread.state === "blocked"
        ? {
            id: RuntimeRequestId.make(`${thread.id}:blocked`),
            kind: "permission",
            createdAt: updated,
          }
        : null,
    latestVisibleMessage: null,
    latestUserMessageAt: runs.at(-1)?.requestedAt ?? updated,
    hasActionableProposedPlan: false,
    pendingBackgroundTasks: [],
    providerInstanceHistory: [],
    itemCount: room?.conversation?.items.length ?? 1,
    visibleItemCount: room?.conversation?.items.length ?? 1,
  };
}

const STATUS = {
  Pending: "pending",
  InProgress: "running",
  Completed: "completed",
  Failed: "failed",
} satisfies Record<ToolStatus, OrchestrationV2TurnItemStatus>;

const PLAN_STATUS = {
  Pending: "pending",
  InProgress: "running",
  Completed: "completed",
} as const;

type Group = { key: number | string; user: ChatItem | null; sent: Sent | null; items: ChatItem[] };

/** Splits a chat at the messages people wrote. */
function groupsOf({ items }: Conversation, sent: readonly Sent[]): Group[] {
  const groups: Group[] = [];
  for (const item of items) {
    const last = groups.at(-1);
    if (item.kind === "user" || !last) {
      groups.push({
        key: item.seq,
        user: item.kind === "user" ? item : null,
        sent: null,
        items: item.kind === "user" ? [] : [item],
      });
    } else {
      last.items.push(item);
    }
  }
  for (const message of sent) {
    groups.push({ key: message.messageId, user: null, sent: message, items: [] });
  }
  return groups;
}

type Times = { from: string; until: string };

function timesOf(thread: Thread, turns: ReadonlyMap<number | string, Turn>, group: Group): Times {
  if (group.sent) return { from: group.sent.at, until: group.sent.at };
  const turn = turns.get(group.key);
  return turn
    ? { from: turn.at, until: turn.until }
    : { from: thread.updated_at, until: thread.updated_at };
}

function runsOf(
  thread: Thread,
  conversation: Conversation,
  sent: readonly Sent[],
): OrchestrationV2Run[] {
  const turns = new Map<number | string, Turn>(conversation.turns.map((turn) => [turn.seq, turn]));
  const groups = groupsOf(conversation, sent);
  const names = roomOf(thread.id)?.names;
  // The last message in the log is the one being worked on. What was just sent comes after it.
  const current = groups.findLastIndex((group) => !group.sent);
  const fallback = selection(thread);
  return groups.map((group, index) => {
    const { from, until } = timesOf(thread, turns, group);
    const model = turns.get(group.key)?.model;
    const working = index === current && thread.state !== "idle";
    const status = group.sent
      ? thread.state === "idle"
        ? "starting"
        : "queued"
      : working
        ? thread.state === "blocked"
          ? "waiting"
          : "running"
        : "completed";
    const seq = group.user?.seq;
    return {
      id: runIdOf(thread.id, group.key),
      threadId: uiIdOf(thread.id),
      ordinal: index + 1,
      providerInstanceId: fallback.instanceId,
      modelSelection: { ...fallback, model: model ?? fallback.model },
      providerThreadId: null,
      userMessageId: MessageId.make(
        group.sent?.messageId ??
          (seq === undefined ? undefined : names?.get(seq)) ??
          (index === 0 ? firstMessageOf(thread.id) : undefined) ??
          `${thread.id}:${group.key}`,
      ),
      rootNodeId: null,
      activeAttemptId: null,
      status,
      requestedAt: at(from),
      startedAt: group.sent ? null : at(from),
      completedAt: group.sent || working ? null : at(until),
      checkpointId: null,
      contextHandoffId: null,
    };
  });
}

type Base = Omit<
  Extract<OrchestrationV2TurnItem, { type: "reasoning" }>,
  "type" | "text" | "streaming"
>;

const trimmed = (text: string, fallback: string) => text.trim() || fallback;

/** One entry of the log as the rows the timeline draws for it. */
function rowsOf(item: ChatItem, base: Base, live: boolean): OrchestrationV2TurnItem[] {
  switch (item.kind) {
    case "user":
      return [];
    case "text":
      return [
        {
          ...base,
          type: "assistant_message",
          messageId: MessageId.make(base.id),
          text: item.text,
          streaming: live,
          ...(live && { status: "running", completedAt: null }),
        },
      ];
    case "thought":
      return [{ ...base, type: "reasoning", text: item.text, streaming: live }];
    case "plan":
      return [
        {
          ...base,
          type: "todo_list",
          planId: PlanId.make(base.id),
          steps: item.steps.map((step, index) => ({
            id: `${index}`,
            text: trimmed(step.content, "Step"),
            status: PLAN_STATUS[step.status],
          })),
        },
      ];
    case "question":
      return [
        {
          ...base,
          type: "system_notice",
          message: [item.text, item.detail].filter(Boolean).join("\n"),
        },
      ];
    case "note":
      return item.failed
        ? [
            {
              ...base,
              status: "failed",
              type: "error",
              failure: {
                class: "provider_error",
                message: trimmed(item.text, "The agent stopped with an error.").slice(0, 4096),
                code: null,
                retryable: null,
              },
            },
          ]
        : [{ ...base, type: "system_notice", message: item.text }];
    case "tool": {
      const status = STATUS[item.status];
      const row = { ...base, status, ...(status === "running" && { completedAt: null }) };
      if (item.files.length > 0) {
        return item.files.map((file, index) => ({
          ...row,
          id: TurnItemId.make(`${base.id}:${index}`),
          type: "file_change",
          fileName: trimmed(file.path, "file"),
          additions: file.added,
          deletions: file.removed,
          operation: item.tool === "Delete" ? "delete" : item.name === "Write" ? "create" : "edit",
          ...(file.hunks.length > 0 && {
            diffStr: `--- a/${file.path}\n+++ b/${file.path}\n${hunksToPatch(file.hunks)}`,
          }),
        }));
      }
      if (item.tool === "Execute") {
        return [
          {
            ...row,
            type: "command_execution",
            input: item.about || item.name,
            output: item.output,
          },
        ];
      }
      if (item.tool === "Search") {
        return [{ ...row, type: "file_search", pattern: item.about }];
      }
      if (item.tool === "Fetch" && !item.about.startsWith("http")) {
        return [{ ...row, type: "web_search", patterns: [item.about] }];
      }
      return [
        {
          ...row,
          type: "dynamic_tool",
          toolName: trimmed(item.name, "Tool"),
          input: item.tool === "Read" ? { file_path: item.about } : { description: item.about },
          ...(item.output && { output: item.output }),
        },
      ];
    }
    default: {
      const _exhaustive: never = item;
      return _exhaustive;
    }
  }
}

function itemsOf(
  thread: Thread,
  conversation: Conversation,
  sent: readonly Sent[],
  runs: readonly OrchestrationV2Run[],
) {
  const threadId = uiIdOf(thread.id);
  const newest = conversation.items.at(-1);
  const rows: OrchestrationV2TurnItem[] = [];
  groupsOf(conversation, sent).forEach((group, index) => {
    const run = runs[index];
    if (!run) return;
    const base = (key: number | string, time: DateTime.Utc): Base => ({
      id: TurnItemId.make(`${thread.id}:${key}`),
      threadId,
      runId: run.id,
      nodeId: null,
      providerThreadId: null,
      providerTurnId: null,
      nativeItemRef: null,
      parentItemId: null,
      ordinal: rows.length,
      status: "completed",
      title: null,
      startedAt: time,
      completedAt: time,
      updatedAt: time,
    });
    const text = group.sent?.text ?? (group.user?.kind === "user" ? group.user.text : null);
    if (text !== null) {
      rows.push({
        ...base(group.key, run.requestedAt),
        type: "user_message",
        messageId: run.userMessageId,
        text,
        attachments: [],
        inputIntent: "turn_start",
        createdBy: "user",
        creationSource: "web",
      });
    }
    const end = run.completedAt ?? run.requestedAt;
    group.items.forEach((item, place) => {
      // The log says when a turn began and ended, not when each step did.
      const time = place === group.items.length - 1 ? end : run.requestedAt;
      const live = item === newest && thread.state === "working";
      for (const row of rowsOf(item, base(item.seq, time), live)) {
        rows.push({ ...row, ordinal: rows.length });
      }
    });
  });
  return rows;
}

/** Everything the chat view shows of a thread. */
export function projectionOf(
  thread: Thread,
  place: Place,
  conversation: Conversation,
): OrchestrationV2ThreadProjection {
  const sent = roomOf(thread.id)?.sent ?? [];
  const runs = runsOf(thread, conversation, sent);
  const turnItems = itemsOf(thread, conversation, sent, runs);
  const app = common(thread, place, marksOf(uiIdOf(thread.id)));
  return {
    thread: app,
    runs,
    attempts: [],
    nodes: [],
    subagents: [],
    providerSessions: [],
    providerThreads: [],
    providerTurns: [],
    runtimeRequests: [],
    messages: [],
    plans: [],
    turnItems,
    checkpointScopes: [],
    checkpoints: [],
    contextHandoffs: [],
    contextTransfers: [],
    visibleTurnItems: turnItems.map((item, position): OrchestrationV2ProjectedTurnItem => ({
      position,
      visibility: "local",
      sourceThreadId: item.threadId,
      sourceItemId: item.id,
      item,
    })),
    updatedAt: app.updatedAt,
  };
}

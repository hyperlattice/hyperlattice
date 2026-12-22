/**
 * Answers the interface from Hyperlattice's daemon. The interface was written for a server per
 * environment. Here each machine is an environment, and all of them go through this machine's
 * daemon.
 */
import { invoke, isTauri } from "@tauri-apps/api/core";
import {
  type ConnectionAttemptError,
  type ConnectionCatalogEntry,
  BearerConnectionCredential,
  BearerConnectionProfile,
  BearerConnectionRegistration,
  BearerConnectionTarget,
  ConnectionTransientError,
  type EnvironmentConnectionLease,
  type PlatformConnectionRegistration,
  PrimaryConnectionRegistration,
  PrimaryConnectionTarget,
  type RouteCheck,
} from "@t3tools/client-runtime/connection";
import type { WsRpcProtocolClient } from "@t3tools/client-runtime/rpc";
import {
  AuthStandardClientScopes,
  EnvironmentId,
  type LaunchEditorInput,
  ORCHESTRATION_PROTOCOL_VERSION,
  ORCHESTRATION_V2_WS_METHODS as THREADS,
  type OrchestrationV2Command,
  type OrchestrationV2ShellStreamItem,
  type OrchestrationV2ThreadShell,
  type OrchestrationV2ThreadLaunchInput,
  type OrchestrationV2ThreadLaunchResult,
  type OrchestrationV2ThreadStreamItem,
  type RuntimeMode,
  type ReviewDiffPreviewInput,
  type ReviewDiffPreviewResult,
  type ReviewDiffFileContentsInput,
  type ReviewDiffFileContentsResult,
  ServerConfig,
  type ServerSettings,
  type ServerSettingsPatch,
  type ThreadId as UiThreadId,
  type VcsBranchStatus,
  type VcsStatusLocalResult,
  type VcsStatusStreamEvent,
  WS_METHODS,
  WsRpcGroup,
} from "@t3tools/contracts";
import { DEFAULT_RESOLVED_KEYBINDINGS } from "@t3tools/shared/keybindings";
import { applyServerSettingsPatch } from "@t3tools/shared/serverSettings";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Queue from "effect/Queue";
import * as Schema from "effect/Schema";
import type * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import { RpcSchema } from "effect/rpc";
import * as v from "valibot";

import { APP_VERSION } from "../branding";
import { remember, roomOf, watchChat } from "./chats";
import { daemon, describe } from "./daemon";
import { type Marks, mark } from "./marks";
import { filePatch, statOf } from "./patch";
import {
  Diff,
  type FileDiff,
  type Freedom,
  type MachineId,
  ThreadId,
  type Tool,
  type Worktree,
} from "./protocol";
import {
  forgetStart,
  sessionOf,
  start,
  startingChat,
  startingOn,
  uiIdOf,
  watchStarts,
} from "./starts";
import { layOut, projectionOf, providersOf, shellOf, UNKNOWN_MODEL } from "./threads";

const SETTINGS = "hyperlattice:interface-settings:v1";
const DIFF_MS = 3000;

/** Newer than anything the interface kept from an earlier run. */
let sequence = Date.now();
const next = () => ++sequence;

export class NotReadyError extends Schema.TaggedError<NotReadyError>()("NotReadyError", {
  message: Schema.String,
}) {}

const failed = (cause: unknown) => new NotReadyError({ message: describe(cause) });
const ask = <A>(run: () => Promise<A>) => Effect.tryPromise({ try: run, catch: failed });

function platform() {
  const agent = navigator.userAgent;
  const os = agent.includes("Windows") ? "windows" : agent.includes("Mac") ? "darwin" : "linux";
  return { os, arch: "x64" };
}

/** Someone else's device also says whose it is. */
function labelOf(machine: MachineId) {
  const { machines, status } = daemon.getSnapshot();
  const known = machines.get(machine);
  if (!known) return "This machine";
  return known.owner && machine !== status?.machine.id
    ? `${known.name} · ${known.owner}`
    : known.name;
}

export function descriptorOf(machine: MachineId) {
  return {
    environmentId: EnvironmentId.make(machine),
    label: labelOf(machine),
    platform: platform(),
    serverVersion: APP_VERSION,
    orchestrationProtocolVersion: ORCHESTRATION_PROTOCOL_VERSION,
    capabilities: { repositoryIdentity: true },
  };
}

export const authentication = {
  policy: "loopback-browser",
  bootstrapMethods: ["one-time-token"],
  sessionMethods: ["browser-session-cookie"],
  sessionCookieName: "hyperlattice",
};

const decodeConfig = Schema.decodeUnknownSync(ServerConfig);
const settingsListeners = new Set<() => void>();
let patches: unknown = {};
try {
  patches = JSON.parse(localStorage.getItem(SETTINGS) ?? "{}");
} catch {
  // Falls back to the defaults.
}

function configOf(machine: MachineId): ServerConfig {
  const { threads, status, machines } = daemon.getSnapshot();
  const here = status?.machine.id === machine;
  const providers = providersOf(
    [...threads.values()].filter((thread) => thread.machine === machine),
    machines.get(machine)?.agents ?? [],
  );
  const build = (settings: unknown) =>
    decodeConfig({
      environment: descriptorOf(machine),
      auth: authentication,
      cwd: "/",
      keybindingsConfigPath: "keybindings.json",
      keybindings: [],
      issues: [],
      providers: [],
      availableEditors: here ? ["vscode", "cursor"] : [],
      observability: {
        logsDirectoryPath: "daemon.log",
        localTracingEnabled: false,
        otlpTracesEnabled: false,
        otlpMetricsEnabled: false,
        relayTracingAllowed: false,
      },
      settings,
      shellResumeCompletionMarker: true,
      threadResumeCompletionMarker: true,
    });
  let config: ServerConfig;
  try {
    config = build(patches);
  } catch {
    // Settings from a version that knew other ones.
    config = build({});
  }
  // The app hides tools that it doesn't come with unless the settings list them.
  const listed = providers.map(({ instanceId, driver }) => [instanceId, { driver, enabled: true }]);
  return {
    ...config,
    keybindings: DEFAULT_RESOLVED_KEYBINDINGS,
    providers,
    settings: {
      ...config.settings,
      providerInstances: { ...Object.fromEntries(listed), ...config.settings.providerInstances },
    },
  };
}

/** A stream of what `read` returns, sent again whenever `watch` calls back and it changed. */
function live<A>(
  read: () => A | null,
  watch: (changed: () => void) => () => void,
): Stream.Stream<A> {
  return Stream.unwrap(
    Effect.gen(function* () {
      const queue = yield* Queue.unbounded<A>();
      let last: string | null = null;
      const send = () => {
        const value = read();
        if (value === null) return;
        const text = JSON.stringify(value);
        if (text === last) return;
        last = text;
        Queue.offerUnsafe(queue, value);
      };
      const stop = watch(send);
      yield* Effect.addFinalizer(() => Effect.sync(stop));
      send();
      return Stream.fromQueue(queue);
    }),
  );
}

function every(milliseconds: number, run: () => void) {
  const timer = setInterval(() => {
    if (!document.hidden) run();
  }, milliseconds);
  return () => clearInterval(timer);
}

function localStatus(tree: Worktree, files: readonly FileDiff[]): VcsStatusLocalResult {
  const changed = files.map((file) => {
    const { additions, deletions } = statOf(file);
    return { path: file.path, insertions: additions, deletions };
  });
  return {
    isRepo: true,
    hasPrimaryRemote: false,
    isDefaultRef: tree.branch === "main" || tree.branch === "master",
    refName: tree.branch,
    hasWorkingTreeChanges: changed.length > 0,
    workingTree: {
      ...(tree.path && { rootPath: tree.path }),
      files: changed,
      insertions: changed.reduce((sum, file) => sum + file.insertions, 0),
      deletions: changed.reduce((sum, file) => sum + file.deletions, 0),
    },
  };
}

const NO_REPOSITORY: VcsStatusLocalResult = {
  isRepo: false,
  hasPrimaryRemote: false,
  isDefaultRef: false,
  refName: null,
  hasWorkingTreeChanges: false,
  workingTree: { files: [], insertions: 0, deletions: 0 },
};

async function hashOf(text: string) {
  const bytes = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text));
  return Array.from(new Uint8Array(bytes), (byte) => byte.toString(16).padStart(2, "0")).join("");
}

const FREEDOM = {
  "approval-required": "read",
  "auto-accept-edits": "edit",
  auto: "edit",
  "full-access": "full",
} satisfies Record<RuntimeMode, Freedom>;

const AGENTS: ReadonlyMap<string, Tool> = new Map([
  ["claudeAgent", "claude_code"],
  ["codex", "codex"],
]);

/** Whether others may join the next thread started on this device. Starts over each time. */
let joinable = false;
const joinableListeners = new Set<() => void>();
export const nextThread = {
  isJoinable: () => joinable,
  setJoinable: (value: boolean) => {
    joinable = value;
    for (const listener of joinableListeners) listener();
  },
  subscribe: (listener: () => void) => {
    joinableListeners.add(listener);
    return () => {
      joinableListeners.delete(listener);
    };
  },
};

function handlersFor(machine: MachineId) {
  const own = () => [
    ...startingOn(machine),
    ...[...daemon.getSnapshot().threads.values()].filter((thread) => thread.machine === machine),
  ];
  const layout = () => layOut(machine, own(), daemon.getSnapshot().worktrees);

  const shells = () => {
    const { projects, places } = layout();
    const threads: OrchestrationV2ThreadShell[] = [];
    const archivedThreads: OrchestrationV2ThreadShell[] = [];
    for (const thread of own()) {
      const place = places.get(thread.id);
      if (!place) continue;
      const shell = shellOf(thread, place);
      (shell.archivedAt ? archivedThreads : threads).push(shell);
    }
    return { projects, threads, archivedThreads };
  };

  const find = (id: string) => {
    const session = sessionOf(id);
    return own().find((thread) => thread.id === session || thread.id === id);
  };

  /** The worktree in a folder. Another person's stands under its repository's name. */
  const treeAt = (folder: string) => {
    const trees = [...daemon.getSnapshot().worktrees.values()].filter(
      (tree) => tree.machine === machine,
    );
    return (
      trees.find(({ path }) => path === folder) ?? trees.find(({ repo }) => repo.name === folder)
    );
  };

  const changesIn = async (tree: Worktree, base: "head" | "branch" = "head") => {
    const params = { machine, worktree: tree.id, base };
    return (await daemon.call({ method: "diff", params }, Diff)).files;
  };

  const vcsStatus = async (folder: string) => {
    const tree = treeAt(folder);
    return tree ? localStatus(tree, await changesIn(tree)) : NO_REPOSITORY;
  };

  const changeMarks = (thread: string, change: Marks) =>
    Effect.sync(() => {
      mark(thread, change);
      marksChanged();
      return { sequence: next() };
    });

  const launch = (input: OrchestrationV2ThreadLaunchInput) =>
    ask(async (): Promise<OrchestrationV2ThreadLaunchResult> => {
      const { workspaceStrategy: place, initialMessage: message, modelSelection } = input;
      if (!message?.text.trim()) throw new Error("Write a message first.");
      if (message.attachments.length > 0) {
        throw new Error("Hyperlattice can't send attachments yet.");
      }
      if (place.type === "worktree") {
        throw new Error("Hyperlattice can't create worktrees yet. Choose the current checkout.");
      }
      const root = layout().projects.find(({ id }) => id === input.projectId)?.workspaceRoot;
      const folder = place.type === "existing_worktree" ? place.worktreePath : root;
      const tree = folder === undefined ? undefined : treeAt(folder);
      if (!tree) throw new Error("Threads can only start in a Git repository here.");
      const agent = AGENTS.get(modelSelection.instanceId);
      if (!agent) throw new Error("Choose Claude or Codex to start a thread.");
      const id = v.parse(ThreadId, input.threadId ?? crypto.randomUUID());
      const thread = {
        id,
        machine,
        worktree: tree.id,
        agent,
        model: modelSelection.model === UNKNOWN_MODEL ? null : modelSelection.model,
        title: input.title,
        text: message.text,
        messageId: message.messageId ?? `${id}:first`,
        at: new Date().toISOString(),
      };
      await start(thread, { freedom: FREEDOM[input.runtimeMode], open: joinable });
      nextThread.setJoinable(false);
      const found = find(id);
      const at = found && layout().places.get(found.id);
      const conversation = startingChat(id);
      if (!found || !at || !conversation) throw new Error("The thread could not be shown.");
      return {
        threadId: uiIdOf(id),
        projection: projectionOf(found, at, conversation),
        resumed: false,
      };
    });

  const dispatch = (command: OrchestrationV2Command) => {
    const now = new Date().toISOString();
    const accepted = Effect.sync(() => ({ sequence: next() }));
    switch (command.type) {
      case "message.dispatch": {
        const thread = find(command.threadId);
        if (!thread) return Effect.fail(failed(new Error("This thread no longer exists.")));
        if (startingChat(thread.id)) {
          return Effect.fail(failed(new Error("This thread hasn't started. Start a new one.")));
        }
        if (command.attachments.length > 0) {
          return Effect.fail(failed(new Error("Hyperlattice can't send attachments yet.")));
        }
        return ask(async () => {
          const { text, messageId } = command;
          const forget = remember(thread.id, { messageId, text, at: now });
          try {
            const params = { machine, thread: thread.id, text };
            await daemon.call({ method: "say", params }, v.null());
          } catch (error) {
            forget();
            throw error;
          }
          return { sequence: next() };
        });
      }
      case "thread.visit":
        return changeMarks(command.threadId, { visitedAt: command.visitedAt });
      case "thread.mark-unread":
        return changeMarks(command.threadId, { visitedAt: null });
      case "thread.archive":
        forgetStart(command.threadId);
        return changeMarks(command.threadId, { archivedAt: now });
      case "thread.unarchive":
        return changeMarks(command.threadId, { archivedAt: null });
      case "thread.settle":
        return changeMarks(command.threadId, { settled: "settled", settledAt: now });
      case "thread.unsettle":
        return changeMarks(command.threadId, { settled: "active", settledAt: null });
      case "thread.snooze":
        return changeMarks(command.threadId, {
          snoozedAt: now,
          snoozedUntil: command.snoozedUntil,
        });
      case "thread.unsnooze":
        return changeMarks(command.threadId, { snoozedAt: null, snoozedUntil: null });
      case "thread.pin":
        return changeMarks(command.threadId, {
          pinnedAt: now,
          pinOrder: command.orderKey ?? null,
        });
      case "thread.unpin":
        return changeMarks(command.threadId, { pinnedAt: null, pinOrder: null });
      case "thread.pin.reorder":
        return changeMarks(command.threadId, { pinOrder: command.orderKey });
      case "thread.active.reorder":
        return changeMarks(command.threadId, { activeOrder: command.orderKey, activeOrderAt: now });
      case "thread.metadata.update":
        return command.title
          ? changeMarks(command.threadId, { title: command.title })
          : Effect.fail(failed(new Error("Hyperlattice can only rename threads so far.")));
      // The tool that runs the thread decides these.
      case "thread.model-selection.set":
      case "thread.runtime-mode.set":
      case "thread.interaction-mode.set":
        return accepted;
      default:
        return Effect.fail(failed(new Error("Hyperlattice can't do this yet.")));
    }
  };

  return {
    [THREADS.dispatchCommand]: dispatch,
    [THREADS.launchThread]: launch,

    [THREADS.subscribeShell]: () =>
      Stream.merge(
        live(shells, watchThreads).pipe(
          Stream.map((state): OrchestrationV2ShellStreamItem => ({
            kind: "snapshot",
            snapshot: { schemaVersion: 1, snapshotSequence: next(), ...state },
          })),
          Stream.flatMap((item) =>
            Stream.make<ReadonlyArray<OrchestrationV2ShellStreamItem>>(item, {
              kind: "synchronized",
            }),
          ),
        ),
        Stream.never,
      ),

    [THREADS.subscribeThread]: (input: { readonly threadId: UiThreadId }) => {
      const first = find(input.threadId);
      if (!first) return Stream.fail(failed(new Error("This thread no longer exists.")));
      return live(
        () => {
          const thread = find(input.threadId);
          const place = thread && layout().places.get(thread.id);
          const conversation =
            thread && (startingChat(thread.id) ?? roomOf(thread.id)?.conversation);
          return thread && place && conversation ? projectionOf(thread, place, conversation) : null;
        },
        (changed) => {
          // A thread that starts gets its session, and so its log, while it is on screen.
          let watched: ThreadId | null = null;
          let stopChat = () => {};
          const follow = () => {
            const thread = find(input.threadId);
            const session = thread && !startingChat(thread.id) ? thread.id : null;
            if (session !== watched) {
              stopChat();
              watched = session;
              stopChat = session ? watchChat(machine, session, changed) : () => {};
            }
            changed();
          };
          const stopThreads = watchThreads(follow);
          follow();
          return () => {
            stopThreads();
            stopChat();
          };
        },
      ).pipe(
        Stream.flatMap((projection) =>
          Stream.make<ReadonlyArray<OrchestrationV2ThreadStreamItem>>(
            { kind: "snapshot", snapshotSequence: next(), projection },
            { kind: "synchronized" },
          ),
        ),
      );
    },

    [THREADS.getThreadFamily]: ({ threadId }: { readonly threadId: UiThreadId }) =>
      Effect.sync(() => {
        const { threads, archivedThreads } = shells();
        return {
          snapshotSequence: next(),
          threads: [...threads, ...archivedThreads].filter(({ id }) => id === threadId),
        };
      }),
    [THREADS.getThreadTitles]: ({ threadIds }: { readonly threadIds: ReadonlyArray<UiThreadId> }) =>
      Effect.sync(() =>
        Object.fromEntries(
          [...shells().threads, ...shells().archivedThreads]
            .filter(({ id }) => threadIds.includes(id))
            .map(({ id, title }) => [id, title]),
        ),
      ),
    [THREADS.getArchivedShellSnapshot]: () =>
      Effect.sync(() => {
        const { projects, archivedThreads } = shells();
        return { schemaVersion: 1, snapshotSequence: next(), projects, threads: archivedThreads };
      }),
    [THREADS.getWorktreeThreadIds]: ({ worktreePath }: { readonly worktreePath?: string }) =>
      Effect.sync(() => ({
        threadIds: shells()
          .threads.filter((thread) => thread.worktreePath === worktreePath)
          .map(({ id }) => id),
      })),

    [WS_METHODS.serverGetConfig]: () => Effect.sync(() => configOf(machine)),
    [WS_METHODS.serverGetSettings]: () => Effect.sync(() => configOf(machine).settings),
    [WS_METHODS.serverUpdateSettings]: ({ patch }: { readonly patch: ServerSettingsPatch }) =>
      Effect.sync((): ServerSettings => {
        const settings = applyServerSettingsPatch(configOf(machine).settings, patch);
        patches = settings;
        localStorage.setItem(SETTINGS, JSON.stringify(settings));
        for (const listener of settingsListeners) listener();
        return settings;
      }),
    [WS_METHODS.subscribeServerConfig]: () => subscribeConfig(machine),
    [WS_METHODS.subscribeServerLifecycle]: () =>
      Stream.merge(
        Stream.sync(() => ({
          version: 1,
          sequence: next(),
          type: "welcome",
          payload: { environment: descriptorOf(machine), cwd: "/", projectName: "Hyperlattice" },
        })),
        Stream.never,
      ),

    [WS_METHODS.subscribeVcsStatus]: ({ cwd }: { readonly cwd: string }) =>
      polled(DIFF_MS, () => vcsStatus(cwd)).pipe(
        Stream.map((local, index): VcsStatusStreamEvent =>
          index === 0 ? { _tag: "snapshot", local, remote: null } : { _tag: "localUpdated", local },
        ),
      ),
    [WS_METHODS.vcsRefreshStatus]: ({ cwd }: { readonly cwd: string }) =>
      ask(async () => ({
        ...(await vcsStatus(cwd)),
        hasUpstream: false,
        aheadCount: 0,
        behindCount: 0,
        pr: null,
      })),
    [WS_METHODS.subscribeVcsBranch]: ({ cwd }: { readonly cwd: string }) =>
      live((): VcsBranchStatus => {
        const tree = treeAt(cwd);
        return { refName: tree?.branch ?? null, isRepo: tree !== undefined };
      }, watchThreads),
    [WS_METHODS.vcsListRefs]: ({ cwd }: { readonly cwd: string }) =>
      Effect.sync(() => {
        const repository = treeAt(cwd)?.repo.id;
        const trees = [...daemon.getSnapshot().worktrees.values()].filter(
          (tree) => tree.machine === machine && tree.repo.id === repository && tree.branch,
        );
        return {
          refs: trees.flatMap(({ branch, path }) =>
            branch
              ? [
                  {
                    name: branch,
                    current: path === cwd,
                    isDefault: branch === "main" || branch === "master",
                    worktreePath: path,
                  },
                ]
              : [],
          ),
          isRepo: repository !== undefined,
          hasPrimaryRemote: false,
          nextCursor: null,
          totalCount: trees.length,
        };
      }),

    [WS_METHODS.reviewGetDiffPreview]: (input: ReviewDiffPreviewInput) =>
      ask(async (): Promise<ReviewDiffPreviewResult> => {
        const tree = treeAt(input.cwd);
        const wanted = new Set(
          [input.file, ...(input.files ?? [])].flatMap((file) =>
            file && "path" in file ? [file.path] : [],
          ),
        );
        const sourceOf = async (kind: "working-tree" | "branch-range") => {
          // Other people only share what isn't committed yet.
          const base =
            kind === "branch-range" && daemon.getSnapshot().status?.machine.id === machine
              ? "branch"
              : "head";
          const all = tree ? await changesIn(tree, base) : [];
          const files = wanted.size > 0 ? all.filter(({ path }) => wanted.has(path)) : all;
          const diff = files.map(filePatch).join("");
          return {
            id: kind,
            kind,
            title: kind === "working-tree" ? "Working tree" : "Changes",
            baseRef: null,
            headRef: tree?.branch ?? null,
            diff,
            diffHash: await hashOf(diff),
            truncated: false,
            files: files.map((file) => ({
              path: file.path,
              previousPath: null,
              ...statOf(file),
            })),
          };
        };
        const kinds: readonly ("working-tree" | "branch-range")[] =
          input.commitSha !== undefined
            ? []
            : input.sourceKind
              ? [input.sourceKind]
              : ["working-tree", "branch-range"];
        return {
          cwd: input.cwd,
          generatedAt: DateTime.nowUnsafe(),
          sources: await Promise.all(kinds.map(sourceOf)),
        };
      }),
    [WS_METHODS.reviewGetDiffFileContents]: (_: ReviewDiffFileContentsInput) =>
      Effect.fail(
        failed(new Error("Hyperlattice can't show the unchanged lines yet.")),
      ) as Effect.Effect<ReviewDiffFileContentsResult, NotReadyError>,

    [WS_METHODS.shellOpenInEditor]: ({ cwd, editor }: LaunchEditorInput) =>
      ask(async () => {
        await invoke("open_in", { editor: editor === "vscode" ? "code" : editor, path: cwd });
      }),

    // Pages whose features Hyperlattice doesn't have yet. They open and are empty.
    [WS_METHODS.subscribeTerminalMetadata]: () => still({ type: "snapshot", terminals: [] }),
    [WS_METHODS.workflowsSubscribe]: () => still({ workflows: [], runs: [], questions: [] }),
    [WS_METHODS.scheduledTasksSubscribe]: () => still({ tasks: [] }),
    [WS_METHODS.homeWidgetsSubscribe]: () => still({ widgets: [] }),
    [WS_METHODS.subscribeProjectClones]: () => still([]),
    [WS_METHODS.subscribeDiscoveredLocalServers]: () =>
      still({ servers: [], scannedAt: new Date().toISOString() }),
    [WS_METHODS.subscribeAuthAccess]: () =>
      still({
        version: 1,
        revision: 1,
        type: "snapshot",
        payload: { pairingLinks: [], clientSessions: [] },
      }),
    [WS_METHODS.previewList]: () =>
      Effect.succeed({ sessions: [], serverEpoch: "hyperlattice", revision: 0 }),
    [WS_METHODS.serverReportClientActivity]: () => Effect.void,
    [WS_METHODS.serverProbe]: () => Effect.void,
  };
}

const still = <A>(value: A) => Stream.merge(Stream.succeed(value), Stream.never);

function polled<A>(milliseconds: number, read: () => Promise<A>): Stream.Stream<A> {
  let latest: A | null = null;
  return live(
    () => latest,
    (changed) => {
      let busy = false;
      const run = () => {
        if (busy) return;
        busy = true;
        read()
          .then((value) => {
            latest = value;
            changed();
          })
          // The next try may work, and until then the last answer stays.
          .catch(() => undefined)
          .finally(() => {
            busy = false;
          });
      };
      run();
      return every(milliseconds, run);
    },
  );
}

const markListeners = new Set<() => void>();
function marksChanged() {
  for (const listener of markListeners) listener();
}

function watchThreads(changed: () => void) {
  markListeners.add(changed);
  const stops = [daemon.subscribe(changed), watchStarts(changed)];
  return () => {
    markListeners.delete(changed);
    for (const stop of stops) stop();
  };
}

function subscribeConfig(machine: MachineId) {
  return live(
    () => configOf(machine),
    (changed) => {
      settingsListeners.add(changed);
      const stop = daemon.subscribe(changed);
      return () => {
        settingsListeners.delete(changed);
        stop();
      };
    },
  ).pipe(Stream.map((config) => ({ version: 1 as const, type: "snapshot" as const, config })));
}

function isOnline(machine: MachineId) {
  const { link, machines } = daemon.getSnapshot();
  return link.kind === "live" && machines.get(machine)?.online === true;
}

const offline = (machine: MachineId) =>
  new ConnectionTransientError({
    reason: "endpoint-unavailable",
    detail:
      daemon.getSnapshot().link.kind === "live"
        ? `${descriptorOf(machine).label} is offline.`
        : "Hyperlattice's daemon isn't running.",
  });

function sessionFor(machine: MachineId): EnvironmentConnectionLease["session"] {
  const handlers: Record<string, unknown> = handlersFor(machine);
  const client = new Proxy(handlers, {
    get: (target, method: string) =>
      target[method] ??
      (() => {
        const rpc = WsRpcGroup.requests.get(method);
        if (rpc && RpcSchema.isStreamSchema(rpc.successSchema)) return Stream.never;
        return Effect.fail(failed(new Error("Hyperlattice doesn't have this yet.")));
      }),
  });
  return {
    // The proxy answers every method, and the handlers follow the schemas in `contracts`.
    client: client as unknown as WsRpcProtocolClient,
    initialConfig: Effect.sync(() => configOf(machine)),
    subscribeServerConfig: () => subscribeConfig(machine),
    ready: Effect.void,
    probe: Effect.suspend(() => (isOnline(machine) ? Effect.void : Effect.fail(offline(machine)))),
    inboundFrames: Effect.succeed(0),
    awaitingReply: Effect.succeed(false),
    closed: Effect.callback<never, ConnectionAttemptError>((resume) => {
      const stop = daemon.subscribe(() => {
        if (!isOnline(machine)) resume(Effect.fail(offline(machine)));
      });
      return Effect.sync(stop);
    }),
  };
}

function machineOf(environment: string): MachineId | undefined {
  return [...daemon.getSnapshot().machines.keys()].find((id) => id === environment);
}

const origin = () => window.location.origin;
const socketOrigin = () => origin().replace(/^http/, "ws");

/** Opens an environment by its machine instead of over the network. */
export const driver = {
  connect: (
    entry: ConnectionCatalogEntry,
  ): Effect.Effect<EnvironmentConnectionLease, ConnectionAttemptError, Scope.Scope> =>
    Effect.suspend(() => {
      const machine = machineOf(entry.target.environmentId);
      if (!machine || !isOnline(machine)) {
        return Effect.fail(
          machine
            ? offline(machine)
            : new ConnectionTransientError({
                reason: "endpoint-unavailable",
                detail: "This machine is no longer paired.",
              }),
        );
      }
      return Effect.succeed({
        prepared: {
          environmentId: entry.target.environmentId,
          label: descriptorOf(machine).label,
          httpBaseUrl: origin(),
          socketUrl: socketOrigin(),
          httpAuthorization: null,
          target: entry.target,
        },
        session: sessionFor(machine),
        refusedRouteIds: [],
      });
    }),
  preflight: () => Effect.succeed("ready" as const),
  checkHost: () => Effect.succeed<RouteCheck>("unchecked"),
};

/** This machine and the paired ones. */
export const registrations: Stream.Stream<ReadonlyArray<PlatformConnectionRegistration>> = live(
  () => {
    const { machines, status } = daemon.getSnapshot();
    return status
      ? {
          here: status.machine.id,
          all: [...machines.keys()].map((id) => ({ id, name: labelOf(id) })),
        }
      : null;
  },
  (changed) => daemon.subscribe(changed),
).pipe(
  Stream.map(({ here, all }) =>
    all.map(({ id, name }): PlatformConnectionRegistration => {
      const environmentId = EnvironmentId.make(id);
      const urls = { httpBaseUrl: origin(), wsBaseUrl: socketOrigin() };
      if (id === here) {
        return new PrimaryConnectionRegistration({
          target: new PrimaryConnectionTarget({ environmentId, label: name, ...urls }),
        });
      }
      const connectionId = `machine:${id}`;
      return new BearerConnectionRegistration({
        target: new BearerConnectionTarget({ environmentId, label: name, connectionId }),
        profile: new BearerConnectionProfile({ connectionId, environmentId, label: name, ...urls }),
        // Never sent anywhere: the daemon holds the real one.
        credential: new BearerConnectionCredential({ token: "held-by-the-daemon" }),
      });
    }),
  ),
);

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

/** Settles once the daemon has said which machine this is. */
const started = new Promise<MachineId>((resolve) => {
  const stop = daemon.subscribe(() => {
    const here = daemon.getSnapshot().status?.machine.id;
    if (!here) return;
    stop();
    resolve(here);
  });
});

/** Connects to the daemon and answers the few requests that are made over HTTP. */
export function install() {
  const network = window.fetch.bind(window);
  window.fetch = async (input, init) => {
    const url = new URL(input instanceof Request ? input.url : String(input), window.location.href);
    if (url.origin !== origin()) return network(input, init);
    if (url.pathname === "/.well-known/t3/environment") return json(descriptorOf(await started));
    if (url.pathname === "/api/auth/session") {
      return json({
        authenticated: true,
        auth: authentication,
        scopes: AuthStandardClientScopes,
        sessionMethod: "browser-session-cookie",
        expiresAt: "2099-01-01T00:00:00.000Z",
      });
    }
    // Without these, the interface asks over the connection above.
    if (/^\/(api|oauth|\.well-known)\//.test(url.pathname)) return json({}, 404);
    return network(input, init);
  };
  // The app's window has no tabs to open a page in.
  if (isTauri()) {
    document.addEventListener("click", (event) => {
      const link = event.target instanceof Element ? event.target.closest("a") : null;
      if (event.defaultPrevented || !link || !/^https?:/.test(link.href)) return;
      if (link.origin === origin()) return;
      event.preventDefault();
      void invoke("open_link", { url: link.href });
    });
  }
  void daemon.connect({ start: true });
}

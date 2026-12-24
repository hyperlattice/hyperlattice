/**
 * What someone else's linked device may do here. It sees only the threads the owner shares, runs only the agents the
 * owner lets it run, and anything this file does not name is refused, so that new requests start out closed.
 */
import {
  AssetCreateUrlInput,
  AuthSettingsWriteScope,
  EnvironmentAuthorizationError,
  MessageId,
  ORCHESTRATION_V2_WS_METHODS,
  type OrchestrationMessageContext,
  type OrchestrationV2Command,
  type OrchestrationV2Run,
  type OrchestrationV2ShellStreamItem,
  type OrchestrationV2ThreadLaunchInput,
  type ProjectId,
  type ProviderDriverKind,
  type ProviderInstanceId,
  type RunId,
  type RuntimeMode,
  seesThread,
  type ShareableThread,
  ThreadId,
  WS_METHODS,
} from "@t3tools/contracts";
// oxlint-disable-next-line effecttsgo/node-builtin-import -- Read on every request, so it must not wait for a fiber.
import { randomUUID } from "node:crypto";
// oxlint-disable-next-line effecttsgo/node-builtin-import -- See above.
import * as NodePath from "node:path";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";

import * as ServerConfig from "../config.ts";
import { queuedRunModelSelection } from "../orchestration-v2/Orchestrator.ts";
import * as ThreadManagementService from "../orchestration-v2/ThreadManagementService.ts";
import * as ProjectService from "../project/ProjectService.ts";
import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import { guestMessages, noteMessage } from "./guestMessages.ts";
import { noteGuest } from "./guestThreads.ts";
import { sharedAi } from "./sharedAi.ts";
import { familyOf, sees as mayRead, shareable, sharesOf } from "./sharing.ts";

/** What a request needs: nothing more, a shared thread, or a folder of a shared project. */
export const ALLOWED: Readonly<Record<string, "always" | "thread" | "folder" | "asset">> = {
  [WS_METHODS.serverProbe]: "always",
  [WS_METHODS.serverGetConfig]: "always",
  [WS_METHODS.serverGetProviderRuntimeModeLimits]: "always",
  [WS_METHODS.serverReportClientActivity]: "always",
  [WS_METHODS.subscribeServerConfig]: "always",
  [WS_METHODS.subscribeServerLifecycle]: "always",
  [WS_METHODS.assetsPersistChatAttachments]: "always",
  [WS_METHODS.attachmentsCreateUploadUrl]: "always",
  [WS_METHODS.attachmentsDelete]: "always",
  // These three check for themselves.
  [ORCHESTRATION_V2_WS_METHODS.subscribeShell]: "always",
  [ORCHESTRATION_V2_WS_METHODS.dispatchCommand]: "always",
  [ORCHESTRATION_V2_WS_METHODS.launchThread]: "always",
  [ORCHESTRATION_V2_WS_METHODS.subscribeThread]: "thread",
  [ORCHESTRATION_V2_WS_METHODS.subscribeCommandOutput]: "thread",
  [ORCHESTRATION_V2_WS_METHODS.subscribePromptSuggestion]: "thread",
  [ORCHESTRATION_V2_WS_METHODS.getThreadProjection]: "thread",
  [ORCHESTRATION_V2_WS_METHODS.getTurnItem]: "thread",
  [ORCHESTRATION_V2_WS_METHODS.getTurnDiff]: "thread",
  [ORCHESTRATION_V2_WS_METHODS.getFullThreadDiff]: "thread",
  [ORCHESTRATION_V2_WS_METHODS.getNativeChildWork]: "thread",
  [ORCHESTRATION_V2_WS_METHODS.searchThread]: "thread",
  [WS_METHODS.subscribeWorktreeSetup]: "thread",
  [WS_METHODS.subscribeVcsStatus]: "folder",
  [WS_METHODS.subscribeVcsBranch]: "folder",
  [WS_METHODS.vcsRefreshBranch]: "folder",
  [WS_METHODS.vcsRefreshStatus]: "folder",
  [WS_METHODS.vcsListRefs]: "folder",
  [WS_METHODS.assetsCreateUrl]: "asset",
};

const decodeThread = Schema.decodeUnknownOption(Schema.Struct({ threadId: ThreadId }));
const decodeFolder = Schema.decodeUnknownOption(Schema.Struct({ cwd: Schema.String }));
const decodeAsset = Schema.decodeUnknownOption(Schema.toType(AssetCreateUrlInput));

export class GuestRefusal extends Schema.TaggedError<GuestRefusal>()("GuestRefusal", {
  message: Schema.String,
}) {}

const refuse = (message: string) => Effect.fail(new GuestRefusal({ message }));
const NOT_SHARED = "This isn't shared with you.";
const OWNER_DECIDES = "Only the owner of this device can do this.";
const NO_AI = "The owner hasn't shared this AI with you. You can still watch, or use your own.";
const NOT_WRITER = "Only its writer or the owner can change this message.";
/** Fields of a message that only the server itself sets. */
const SERVER_FIELDS = [
  "guestMessageId",
  "notification",
  "linkedSender",
  "scheduledTaskId",
  "senderThreadId",
  "delegatedCompletion",
  "restartContinuationOfRunId",
  "usageLimitContinuationOfRunId",
  "usageLimitRecoveryRequestId",
  "steerFollowUpOfRunId",
  "steerFollowUpAfterRunOrdinal",
] as const;

/** Guests may let an agent edit the project. The owner answers whatever it asks beyond that. */
const limited = (mode: RuntimeMode): RuntimeMode =>
  mode === "approval-required" ? mode : "auto-accept-edits";
const isLimited = (mode: RuntimeMode) => limited(mode) === mode;
/** Agents that keep to that limit on every system. Cursor's has no file sandbox on Windows, for one. */
const LIMITED_DRIVERS: ReadonlySet<string> = new Set(["claudeAgent", "codex"]);
export const forGuests = (driver: ProviderDriverKind) => LIMITED_DRIVERS.has(driver);

const folderKey = (path: string) => {
  const full = NodePath.resolve(path);
  return process.platform === "win32" ? full.toLowerCase() : full;
};

export interface Guest {
  readonly check: (
    method: string,
    payload: unknown,
  ) => Effect.Effect<void, EnvironmentAuthorizationError>;
  /** Leaves out what is not shared. The place in the stream is kept. */
  readonly shell: (item: OrchestrationV2ShellStreamItem) => OrchestrationV2ShellStreamItem;
  /** The agents it may run now, by their provider instance IDs. */
  readonly ai: () => ReadonlySet<string>;
  /** The command to run instead, which names the AI that was checked. */
  readonly command: (
    command: OrchestrationV2Command,
  ) => Effect.Effect<OrchestrationV2Command, GuestRefusal>;
  readonly launch: (
    input: OrchestrationV2ThreadLaunchInput,
  ) => Effect.Effect<OrchestrationV2ThreadLaunchInput, GuestRefusal>;
}

/** The guest on the other end of this connection, if it is one. */
export const CurrentGuest = Context.Reference<Guest | null>("hyperlattice/CurrentGuest", {
  defaultValue: () => null,
});

/** Says who wrote a message. A client may have copied this from another message, or made it up. */
const signed = (
  context: OrchestrationMessageContext | undefined,
  name: string | null,
): OrchestrationMessageContext => {
  const { sender: _sender, ...rest } = context ?? { version: 1 as const, records: [] };
  return name === null ? rest : { ...rest, sender: { name } };
};

/** The launch the owner's own devices send. A client may have copied a sender, or made it up. */
export const ownerLaunch = (
  input: OrchestrationV2ThreadLaunchInput,
): OrchestrationV2ThreadLaunchInput =>
  input.initialMessage?.context === undefined
    ? input
    : {
        ...input,
        initialMessage: {
          ...input.initialMessage,
          context: signed(input.initialMessage.context, null),
        },
      };

/** What the owner's own devices send. */
export const ownerCommand = Effect.fn("Guest.ownerCommand")(function* (
  command: OrchestrationV2Command,
) {
  if (command.type === "queued-run.edit") {
    const { baseDir } = yield* ServerConfig.ServerConfig;
    const threads = yield* ThreadManagementService.ThreadManagementService;
    const { runs } = yield* threads
      .getThreadRecords(command.threadId, ["runs"], { runIds: [command.runId] })
      .pipe(Effect.mapError(() => new GuestRefusal({ message: "This message can't be read." })));
    const run = runs.find(({ id }) => id === command.runId);
    if (run !== undefined && guestMessages(baseDir).has(run.userMessageId)) {
      return yield* refuse("Someone else wrote this message. You can cancel it, not change it.");
    }
  }
  return "context" in command && command.context !== undefined
    ? { ...command, context: signed(command.context, null) }
    : command;
});

export const make = Effect.fn("Guest.make")(function* (link: string, name: string) {
  const { baseDir } = yield* ServerConfig.ServerConfig;
  const threads = yield* ThreadManagementService.ThreadManagementService;
  const projects = yield* ProjectService.ProjectService;
  const providers = yield* ProviderInstanceRegistry.ProviderInstanceRegistry;
  // What this connection was shown. Worktrees are outside their project's folder.
  const shown = new Set<ThreadId>();
  const folders = new Set<string>();

  /** Every thread this connection has heard of, seen or not: others may come out of it. */
  const known = new Map<string, ShareableThread>();
  const shares = () => sharesOf(baseDir, link);
  const isShared = (project: ProjectId) => Object.hasOwn(shares(), project);
  const seesShell = (thread: Parameters<typeof shareable>[0], now = shares()) =>
    seesThread(now, shareable(thread), (id) => known.get(id));
  const ai = () => sharedAi(baseDir, link);

  const threadOf = Effect.fnUntraced(function* (id: ThreadId) {
    const thread = yield* threads.getThreadShell(id).pipe(Effect.orElseSucceed(() => null));
    if (thread === null || !isShared(thread.projectId)) return null;
    return mayRead(shares(), yield* familyOf(threads, thread)) ? thread : null;
  });
  const seesFolder = Effect.fnUntraced(function* (path: string) {
    const key = folderKey(path);
    if (folders.has(key)) return true;
    for (const id of Object.keys(shares())) {
      const project = yield* projects
        .getById(id as ProjectId)
        .pipe(Effect.orElseSucceed(() => Option.none()));
      if (Option.isSome(project) && folderKey(project.value.workspaceRoot) === key) return true;
    }
    return false;
  });
  /** An agent must not start in a folder the guest merely names. */
  const checkPlace = Effect.fnUntraced(function* (
    strategy: { readonly type: string; readonly worktreePath?: string } | undefined,
  ) {
    if (strategy?.type !== "existing_worktree") return;
    if (strategy.worktreePath === undefined || !(yield* seesFolder(strategy.worktreePath))) {
      return yield* refuse(NOT_SHARED);
    }
  });
  const checkAgent = Effect.fnUntraced(function* (id: ProviderInstanceId) {
    const provider = yield* providers.getInstance(id);
    if (provider === undefined || !forGuests(provider.driverKind)) {
      return yield* refuse("On someone else's device you can only use Claude Code and Codex.");
    }
    if (!ai().has(id)) return yield* refuse(NO_AI);
  });
  const note = (thread: ThreadId, message?: MessageId) =>
    Effect.try({
      try: () => {
        noteGuest(baseDir, thread);
        if (message !== undefined) noteMessage(baseDir, message, thread, link);
      },
      catch: () => new GuestRefusal({ message: "The owner's device could not save this." }),
    });
  /** A guest names its messages itself. It must not take over one that is someone else's. */
  const checkWriter = Effect.fnUntraced(function* (thread: ThreadId, message: MessageId) {
    const writer = guestMessages(baseDir).get(message)?.link;
    if (writer === link) return;
    if (writer !== undefined) return yield* refuse(NOT_WRITER);
    const unread = () => new GuestRefusal({ message: "This thread can't be read." });
    const seen = new Set<ThreadId>();
    const takenIn = Effect.fnUntraced(function* (id: ThreadId) {
      if (seen.has(id)) return false;
      seen.add(id);
      const taken = yield* threads.getMessagesById(id, [message]).pipe(Effect.mapError(unread));
      return taken.has(message);
    });
    // Only this one may be missing. A shell is slow to read, so not one for each listed thread.
    const known = yield* threads.getThreadShell(thread).pipe(Effect.orElseSucceed(() => null));
    if (known !== null && (yield* takenIn(thread))) return yield* refuse(NOT_WRITER);
    for (const location of ["active", "archive"] as const) {
      const snapshot = yield* threads.getShellSnapshot({ location }).pipe(Effect.mapError(unread));
      for (const other of [...snapshot.threads, ...snapshot.archivedThreads]) {
        if (yield* takenIn(other.id)) return yield* refuse(NOT_WRITER);
      }
    }
  });
  /** A thread that this guest may give work to. */
  const writable = Effect.fnUntraced(function* (id: ThreadId) {
    const thread = yield* threadOf(id);
    if (thread === null) return yield* refuse(NOT_SHARED);
    if (!isLimited(thread.runtimeMode)) {
      return yield* refuse(
        "This thread's agent may do anything on its owner's device, so only they can write to it. Start a new thread, or ask them to lower its access.",
      );
    }
    return thread;
  });
  /** Messages that wait in the thread, each with the AI it would run on. */
  const waiting = Effect.fnUntraced(
    function* (threadId: ThreadId) {
      const { thread, runs } = yield* threads.getThreadRecords(threadId, ["runs"], {
        runStatuses: ["queued"],
      });
      if (runs.length === 0) return [];
      const messages = yield* threads.getMessagesById(
        threadId,
        runs.map((run) => run.userMessageId),
      );
      const projection = { thread, messages: [...messages.values()] };
      return runs.map((run) => ({ run, selection: queuedRunModelSelection(projection, run) }));
    },
    Effect.mapError(() => new GuestRefusal({ message: "The messages that wait can't be read." })),
  );
  const waitingRun = Effect.fnUntraced(function* (threadId: ThreadId, id: RunId) {
    const found = (yield* waiting(threadId)).find(({ run }) => run.id === id);
    return found ?? (yield* refuse("This message isn't waiting any more."));
  });
  /** Someone else's messages must not start on an AI that this guest may not run. */
  const checkWaiting = Effect.fnUntraced(function* (
    threadId: ThreadId,
    starts: (run: OrchestrationV2Run) => boolean,
  ) {
    for (const { run, selection } of yield* waiting(threadId)) {
      if (!starts(run) || ai().has(selection.instanceId)) continue;
      return yield* refuse(
        "Messages wait here for an AI that the owner hasn't shared with you, so only the owner can continue.",
      );
    }
  });
  const sees = Effect.fnUntraced(function* (method: string, payload: unknown) {
    switch (Object.hasOwn(ALLOWED, method) ? ALLOWED[method] : undefined) {
      case "always":
        return true;
      case "thread": {
        const input = decodeThread(payload);
        return Option.isSome(input) && (yield* threadOf(input.value.threadId)) !== null;
      }
      case "folder": {
        const input = decodeFolder(payload);
        return Option.isSome(input) && (yield* seesFolder(input.value.cwd));
      }
      case "asset": {
        const input = decodeAsset(payload);
        if (Option.isNone(input)) return false;
        const { resource } = input.value;
        switch (resource._tag) {
          // Its ID is random, and only comes with the thread it is in.
          case "attachment":
          case "environment-theme-background":
            return true;
          case "tool-output-image":
            return (yield* threadOf(resource.threadId)) !== null;
          case "project-favicon":
            return yield* seesFolder(resource.cwd);
          default:
            return false;
        }
      }
      default:
        return false;
    }
  });

  const show = (thread: { readonly id: ThreadId; readonly worktreePath: string | null }) => {
    shown.add(thread.id);
    if (thread.worktreePath !== null) folders.add(folderKey(thread.worktreePath));
  };

  return {
    check: (method, payload) =>
      sees(method, payload).pipe(
        Effect.flatMap((allowed) =>
          allowed
            ? Effect.void
            : Effect.fail(
                new EnvironmentAuthorizationError({
                  message: NOT_SHARED,
                  requiredScope: AuthSettingsWriteScope,
                }),
              ),
        ),
      ),
    shell: (item) => {
      switch (item.kind) {
        case "synchronized":
        case "snapshot-required":
        case "cursor":
          return item;
        case "snapshot": {
          const visible = shares();
          const { olderSettled: _older, ...snapshot } = item.snapshot;
          for (const thread of [...snapshot.threads, ...snapshot.archivedThreads]) {
            known.set(thread.id, shareable(thread));
          }
          const { resolvedRepositoryIdentityRoots: _roots, ...rest } = item;
          const keep = <T extends Parameters<typeof shareable>[0]>(threads: ReadonlyArray<T>) =>
            threads.filter((thread) => seesShell(thread, visible));
          const kept = {
            ...snapshot,
            projects: snapshot.projects.filter((project) => Object.hasOwn(visible, project.id)),
            threads: keep(snapshot.threads),
            archivedThreads: keep(snapshot.archivedThreads),
          };
          for (const project of kept.projects) folders.add(folderKey(project.workspaceRoot));
          for (const thread of [...kept.threads, ...kept.archivedThreads]) show(thread);
          return { ...rest, snapshot: kept };
        }
        case "project.updated":
          if (!isShared(item.project.id)) return { kind: "cursor", sequence: item.sequence };
          folders.add(folderKey(item.project.workspaceRoot));
          return item;
        case "project.removed":
          return isShared(item.projectId) ? item : { kind: "cursor", sequence: item.sequence };
        case "thread.updated":
          known.set(item.thread.id, shareable(item.thread));
          if (seesShell(item.thread)) {
            show(item.thread);
            return item;
          }
          // It may have moved out of a shared project.
          return shown.delete(item.thread.id)
            ? {
                kind: "thread.removed",
                sequence: item.sequence,
                location: item.location,
                threadId: item.thread.id,
              }
            : { kind: "cursor", sequence: item.sequence };
        case "thread.patched":
        case "thread.removed":
          return shown.has(item.threadId) ? item : { kind: "cursor", sequence: item.sequence };
        default: {
          const _exhaustive: never = item;
          return _exhaustive;
        }
      }
    },
    ai,
    command: Effect.fnUntraced(function* (command) {
      switch (command.type) {
        case "message.dispatch": {
          const thread = yield* writable(command.threadId);
          if (SERVER_FIELDS.some((field) => command[field] !== undefined)) {
            return yield* refuse(OWNER_DECIDES);
          }
          if (command.dispatchMode.type === "defer_start") {
            yield* checkPlace(command.dispatchMode.workspaceStrategy);
          }
          if (command.sourcePlanRef && !(yield* threadOf(command.sourcePlanRef.threadId))) {
            return yield* refuse(NOT_SHARED);
          }
          // Without a choice, it would run on what the last waiting message chose.
          const modelSelection = command.modelSelection ?? thread.modelSelection;
          yield* checkAgent(modelSelection.instanceId);
          // Sending also releases the messages that Stop held back.
          yield* checkWaiting(thread.id, (run) => run.queueHeld === true);
          yield* checkWriter(thread.id, command.messageId);
          yield* note(thread.id, command.messageId);
          return { ...command, modelSelection, context: signed(command.context, name) };
        }
        case "thread.model-selection.set": {
          const thread = yield* writable(command.threadId);
          yield* checkAgent(command.modelSelection.instanceId);
          yield* note(thread.id);
          return command;
        }
        case "queued-run.edit": {
          const thread = yield* writable(command.threadId);
          const { run, selection } = yield* waitingRun(thread.id, command.runId);
          // It would put words in someone else's mouth.
          if (guestMessages(baseDir).get(run.userMessageId)?.link !== link) {
            return yield* refuse(NOT_WRITER);
          }
          const modelSelection = command.modelSelection ?? selection;
          yield* checkAgent(modelSelection.instanceId);
          yield* note(thread.id, run.userMessageId);
          return {
            ...command,
            modelSelection,
            // Without it, the message keeps the context it has.
            ...(command.context && { context: signed(command.context, name) }),
          };
        }
        case "queued-message.promote-to-steer": {
          const thread = yield* writable(command.threadId);
          const { selection } = yield* waitingRun(thread.id, command.queuedRunId);
          yield* checkAgent(selection.instanceId);
          return command;
        }
        case "queued-run.reorder": {
          const thread = yield* writable(command.threadId);
          const { selection } = yield* waitingRun(thread.id, command.runId);
          yield* checkAgent(selection.instanceId);
          return command;
        }
        case "queue.resume": {
          const thread = yield* writable(command.threadId);
          if (ai().size === 0) return yield* refuse(NO_AI);
          yield* checkWaiting(thread.id, () => true);
          return command;
        }
        case "thread.interaction-mode.set":
          yield* writable(command.threadId);
          // The interface sets it before it sends a message, which may name another AI.
          if (ai().size === 0) return yield* refuse(NO_AI);
          return command;
        // Whoever may only watch doesn't stop anyone's work either.
        case "run.interrupt":
        case "thread.stop":
        case "queued-run.cancel":
          if ((yield* threadOf(command.threadId)) === null) return yield* refuse(NOT_SHARED);
          if (ai().size === 0) return yield* refuse(NO_AI);
          // Without holdQueue, the next waiting message starts.
          return command.type === "run.interrupt" ? { ...command, holdQueue: true } : command;
        case "thread.visit":
          if ((yield* threadOf(command.threadId)) === null) return yield* refuse(NOT_SHARED);
          return command;
        default:
          return yield* refuse(OWNER_DECIDES);
      }
    }),
    launch: Effect.fnUntraced(function* (input) {
      if (!isShared(input.projectId)) return yield* refuse(NOT_SHARED);
      yield* checkPlace(input.workspaceStrategy);
      yield* checkAgent(input.modelSelection.instanceId);
      if (input.threadId !== undefined) {
        const existing = yield* threads
          .getThreadShell(input.threadId)
          .pipe(Effect.mapError(() => new GuestRefusal({ message: NOT_SHARED })));
        if (
          existing !== null &&
          !(isLimited(existing.runtimeMode) && (yield* threadOf(existing.id)) !== null)
        ) {
          return yield* refuse(OWNER_DECIDES);
        }
      }
      const threadId = input.threadId ?? ThreadId.make(randomUUID());
      const messageId = input.initialMessage?.messageId ?? MessageId.make(randomUUID());
      if (input.initialMessage?.messageId !== undefined) {
        yield* checkWriter(threadId, input.initialMessage.messageId);
      }
      yield* note(threadId, input.initialMessage && messageId);
      return {
        ...input,
        threadId,
        runtimeMode: limited(input.runtimeMode),
        ...(input.initialMessage && {
          initialMessage: {
            ...input.initialMessage,
            messageId,
            context: signed(input.initialMessage.context, name),
          },
        }),
      };
    }),
  } satisfies Guest;
});

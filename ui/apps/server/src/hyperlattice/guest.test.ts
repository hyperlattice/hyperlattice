import * as fs from "node:fs";
import { tmpdir } from "node:os";
import * as path from "node:path";
import {
  CommandId,
  MessageId,
  type ModelSelection,
  type OrchestrationV2Command,
  type OrchestrationV2ThreadLaunchInput,
  ORCHESTRATION_V2_WS_METHODS,
  ProjectId,
  ProviderInstanceId,
  type RuntimeMode,
  type ServerConfig as Config,
  type ServerConfigStreamEvent,
  type ServerProvider,
  ThreadId,
} from "@t3tools/contracts";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Stream from "effect/Stream";
import { afterEach, beforeEach, describe, expect, it } from "vite-plus/test";

import { ServerConfig } from "../config.ts";
import { ThreadManagementService } from "../orchestration-v2/ThreadManagementService.ts";
import { ProjectService } from "../project/ProjectService.ts";
import { ProviderInstanceRegistry } from "../provider/ProviderInstanceRegistry.ts";
import { ServerRuntimeStartup } from "../serverRuntimeStartup.ts";
import { type Guest, make, ownerCommand, ownerLaunch } from "./guest.ts";
import { guestConfigEvents } from "./guestConfig.ts";
import { guestMessages, namingAi, noteMessage } from "./guestMessages.ts";
import { cancelWithdrawn, watch } from "./guestQueue.ts";
import { SHARED_AI } from "./sharedAi.ts";
import { SHARING } from "./sharing.ts";
import { guestLink } from "./subjects.ts";

const LINK = "a1b2";
const project = ProjectId.make("app");
const thread = ThreadId.make("chat");
const NOT_YOURS = /hasn't shared this AI/;

const on = (instance: string): ModelSelection => ({
  instanceId: ProviderInstanceId.make(instance),
  model: "best",
});

interface Queued {
  readonly id: string;
  readonly ai: ModelSelection;
  readonly held?: boolean;
  /** Runs on whatever the thread is set to. */
  readonly follows?: boolean;
  readonly running?: boolean;
  readonly status?: "queued" | "preparing" | "starting" | "running" | "waiting";
}

let baseDir: string;
let current: { projectId: ProjectId; runtimeMode: RuntimeMode; modelSelection: ModelSelection };
let queue: Queued[];
let sent: OrchestrationV2Command[];
let open = new Set<ThreadId>();
let shellReads = 0;

const write = (file: string, content: unknown) =>
  fs.writeFileSync(
    path.join(baseDir, file),
    typeof content === "string" ? content : JSON.stringify(content),
  );
const share = (...ai: string[]) =>
  write(SHARED_AI, { [LINK]: ai, other: ["claudeAgent", "codex"] });

const everything = { since: "2026-01-01T00:00:00.000Z", past: true, show: [], hide: [] };
const shareProject = () =>
  write(SHARING, { [LINK]: { [project]: everything }, other: { [project]: everything } });

beforeEach(() => {
  baseDir = fs.mkdtempSync(path.join(tmpdir(), "hl-guest-"));
  shareProject();
  current = {
    projectId: project,
    runtimeMode: "auto-accept-edits",
    modelSelection: on("claudeAgent"),
  };
  queue = [];
  sent = [];
  open = new Set([thread]);
});
afterEach(() => fs.rmSync(baseDir, { recursive: true, force: true }));

const drivers: Record<string, string> = {
  claudeAgent: "claudeAgent",
  claude_work: "claudeAgent",
  codex: "codex",
  cursor: "cursor",
};

/** Only what guests' requests reach. */
const services = () => {
  const shell = () => ({
    id: thread,
    worktreePath: null,
    createdAt: DateTime.makeUnsafe(0),
    lineage: { parentThreadId: null },
    ...current,
  });
  const threads = {
    getThreadShell: (id: ThreadId) =>
      Effect.sync(() => {
        shellReads += 1;
        return open.has(id) ? { ...shell(), id } : null;
      }),
    getThreadRecords: () =>
      Effect.succeed({
        thread: shell(),
        runs: queue.map(({ id, ai, held, running, status }) => ({
          id,
          status: status ?? (running ? "running" : "queued"),
          queueHeld: held === true,
          userMessageId: `message-${id}`,
          modelSelection: ai,
        })),
      }),
    getMessagesById: (id: ThreadId, ids: ReadonlyArray<string>) =>
      Effect.succeed(
        id !== thread
          ? new Map()
          : new Map(
              queue.flatMap(({ id, follows }) =>
                ids.includes(`message-${id}`)
                  ? [
                      [
                        `message-${id}`,
                        { id: `message-${id}`, ...(follows && { followsThreadSelection: true }) },
                      ] as const,
                    ]
                  : [],
              ),
            ),
      ),
    getShellSnapshot: (options?: { location?: "active" | "archive" }) =>
      Effect.succeed({
        schemaVersion: 1,
        snapshotSequence: 0,
        threads:
          options?.location === "archive" ? [] : [...open].map((id) => ({ ...shell(), id })),
        archivedThreads: [],
      }),
    dispatch: (command: OrchestrationV2Command) =>
      Effect.sync(() => {
        sent.push(command);
        if (command.type === "queued-run.cancel" || command.type === "run.interrupt") {
          queue = queue.filter(({ id }) => id !== command.runId);
        }
      }),
  };
  const providers = {
    getInstance: (id: string) =>
      Effect.succeed(Object.hasOwn(drivers, id) ? { driverKind: drivers[id] } : undefined),
  };
  return Layer.mergeAll(
    Layer.succeed(ServerConfig, { baseDir } as never),
    Layer.succeed(ThreadManagementService, threads as never),
    Layer.succeed(ProjectService, { getById: () => Effect.succeed(Option.none()) } as never),
    Layer.succeed(ProviderInstanceRegistry, providers as never),
    Layer.succeed(ServerRuntimeStartup, {
      enqueueCommand: (effect: unknown) => effect,
    } as never),
  );
};

const guest = (link = LINK) => Effect.runSync(Effect.provide(make(link, "Ada"), services()));

/** The command that would run, or why it was refused. */
const attempt = (command: object, as: Guest = guest()) => {
  const full = { commandId: CommandId.make("c"), threadId: thread, ...command };
  const exit = Effect.runSyncExit(as.command(full as OrchestrationV2Command));
  return Exit.isSuccess(exit)
    ? { ran: exit.value }
    : { refused: String(Option.getOrThrow(Exit.findErrorOption(exit)).message) };
};

const message = (more: object = {}) => ({
  type: "message.dispatch",
  messageId: MessageId.make("hello"),
  text: "Hello",
  attachments: [],
  dispatchMode: { type: "start_immediately" },
  ...more,
});

const launch = (instance: string, as: Guest = guest()) => {
  const input = {
    commandId: CommandId.make("c"),
    projectId: project,
    title: "New",
    modelSelection: on(instance),
    runtimeMode: "full-access",
    interactionMode: "default",
    workspaceStrategy: { type: "root" },
    initialMessage: { text: "Hello", attachments: [] },
  } as unknown as OrchestrationV2ThreadLaunchInput;
  return Effect.runSyncExit(as.launch(input));
};

/** Everything that gives an agent work, for a thread and a queue on Claude. */
const WORK: ReadonlyArray<readonly [string, object]> = [
  ["a message", message()],
  ["a steering message", message({ dispatchMode: { type: "steer_active", targetRunId: "r" } })],
  ["continuing a stopped run", message({ text: "", manualContinuationOfRunId: "r" })],
  ["compacting", message({ text: "/compact", idleCompaction: "onReturn" })],
  ["choosing a model", { type: "thread.model-selection.set", modelSelection: on("claudeAgent") }],
  ["choosing plan mode", { type: "thread.interaction-mode.set", interactionMode: "plan" }],
  ["editing a waiting message", { type: "queued-run.edit", runId: "q", text: "Other" }],
  ["resuming the queue", { type: "queue.resume" }],
  ["reordering the queue", { type: "queued-run.reorder", runId: "q", beforeRunId: null }],
  [
    "sending a waiting message now",
    { type: "queued-message.promote-to-steer", queuedRunId: "q", targetRunId: "r" },
  ],
];
const STOPS: ReadonlyArray<object> = [
  { type: "run.interrupt", runId: "r" },
  { type: "thread.stop" },
  { type: "queued-run.cancel", runId: "q" },
];

describe("a guest's agents", () => {
  beforeEach(() => {
    queue = [{ id: "q", ai: on("claudeAgent"), held: true }];
    noteMessage(baseDir, MessageId.make("message-q"), thread, LINK);
  });

  it.each(WORK)("%s needs an AI that is shared", (_name, command) => {
    share("claudeAgent");
    expect(attempt(command)).toHaveProperty("ran");
    share();
    expect(attempt(command)).toHaveProperty("refused");
    expect(attempt(command, guest("stranger"))).toHaveProperty("refused");
  });

  it.each(WORK)("%s is refused without a readable list", (_name, command) => {
    expect(attempt(command)).toHaveProperty("refused");
    for (const broken of ["", "{", "[]", `{"${LINK}":"claudeAgent"}`, `{"${LINK}":[1]}`]) {
      write(SHARED_AI, broken);
      expect(attempt(command), broken).toHaveProperty("refused");
    }
  });

  it.each(WORK)("%s is refused in a thread with full access", (_name, command) => {
    share("claudeAgent");
    current.runtimeMode = "full-access";
    expect(attempt(command)).toHaveProperty("refused");
  });

  it.each(STOPS)("only watches without an AI: $type is refused", (command) => {
    expect(attempt(command).refused).toMatch(NOT_YOURS);
    share();
    expect(attempt(command).refused).toMatch(NOT_YOURS);
    share("claudeAgent");
    expect(attempt(command)).toHaveProperty("ran");
  });

  it.each(STOPS)("cannot reach a thread that is not shared: $type is refused", (command) => {
    share("claudeAgent");
    write(SHARING, { [LINK]: { [project]: { ...everything, hide: [thread] } } });
    expect(attempt(command).refused).toMatch(/isn't shared/);
  });

  it("can always read", () => {
    const visit = { type: "thread.visit", visitedAt: "2026-12-22T00:00:00.000Z" };
    expect(attempt(visit)).toHaveProperty("ran");
    const check = (method: string) =>
      Effect.runSyncExit(guest().check(method, { threadId: thread }))._tag;
    expect(check(ORCHESTRATION_V2_WS_METHODS.subscribeThread)).toBe("Success");
    expect(check(ORCHESTRATION_V2_WS_METHODS.getFullThreadDiff)).toBe("Success");
  });

  it("does not start the next message by stopping a run", () => {
    share("claudeAgent");
    expect(attempt({ type: "run.interrupt", runId: "r", holdQueue: false }).ran).toMatchObject({
      holdQueue: true,
    });
  });

  it("starts threads only with a shared AI, and never with full access", () => {
    share("codex");
    const started = launch("codex");
    expect(Exit.isSuccess(started) && started.value.runtimeMode).toBe("auto-accept-edits");
    expect(Exit.isFailure(launch("claudeAgent"))).toBe(true);
    // Another account of the same agent is another AI.
    share("claudeAgent");
    expect(Exit.isFailure(launch("claude_work"))).toBe(true);
    // Its limits don't hold on every system, whatever the list says.
    share("cursor");
    expect(Exit.isFailure(launch("cursor"))).toBe(true);
    share("gone");
    expect(Exit.isFailure(launch("gone"))).toBe(true);
  });

  it("follows the list while the guest stays connected", () => {
    const same = guest();
    share("claudeAgent");
    expect(attempt(message(), same)).toHaveProperty("ran");
    share("codex");
    expect(attempt(message(), same).refused).toMatch(NOT_YOURS);
    expect(attempt(message({ modelSelection: on("codex") }), same).refused).toBeDefined();
    queue = [];
    expect(attempt(message({ modelSelection: on("codex") }), same)).toHaveProperty("ran");
    share();
    expect(attempt(message({ modelSelection: on("codex") }), same).refused).toMatch(NOT_YOURS);
  });
});

describe("a guest's message", () => {
  beforeEach(() => share("claudeAgent"));

  it("names the AI that was checked, not the one the queue ends with", () => {
    queue = [{ id: "q", ai: on("codex") }];
    expect(attempt(message()).ran).toMatchObject({ modelSelection: on("claudeAgent") });
  });

  it("does not release someone's messages for an AI that isn't shared", () => {
    queue = [{ id: "q", ai: on("codex"), held: true }];
    expect(attempt(message()).refused).toMatch(/only the owner can continue/);
    expect(attempt({ type: "queue.resume" }).refused).toMatch(/only the owner can continue/);
  });

  it("cannot pass for one that the server sends", () => {
    for (const field of [
      { scheduledTaskId: "t" },
      { senderThreadId: "t" },
      { usageLimitContinuationOfRunId: "r" },
      { restartContinuationOfRunId: "r" },
      { delegatedCompletion: { parentRunId: "r", generation: 1, taskIds: [] } },
      { guestMessageId: "g" },
    ]) {
      expect(attempt(message(field)).refused, Object.keys(field)[0]).toMatch(/Only the owner/);
    }
  });
});

describe("who wrote a message", () => {
  const forged = { version: 1, records: [], sender: { name: "Roy" } };
  const signed = { context: { sender: { name: "Ada" } } };
  const asOwner = (command: object) => {
    const full = { commandId: CommandId.make("c"), threadId: thread, ...command };
    return Effect.runSyncExit(
      Effect.provide(ownerCommand(full as OrchestrationV2Command), services()),
    );
  };
  beforeEach(() => share("claudeAgent"));

  it("is the name the owner's device knows, whatever the guest claims", () => {
    expect(attempt(message()).ran).toMatchObject(signed);
    expect(attempt(message({ context: forged })).ran).toMatchObject(signed);
    const started = launch("claudeAgent");
    expect(Exit.isSuccess(started) && started.value.initialMessage).toMatchObject(signed);
  });

  it("stays when the writer edits it, with the parts that the edit leaves alone", () => {
    queue = [{ id: "q", ai: on("claudeAgent") }];
    noteMessage(baseDir, MessageId.make("message-q"), thread, LINK);
    const edit = { type: "queued-run.edit", runId: "q", text: "Other" };
    expect(attempt({ ...edit, context: forged }).ran).toMatchObject(signed);
    expect(attempt(edit).ran).not.toHaveProperty("context");
  });

  it("is never a guest when the owner sends it", () => {
    const sent = asOwner(message({ context: forged }));
    expect(Exit.isSuccess(sent) && sent.value).toMatchObject({
      context: { version: 1, records: [] },
    });
    expect(Exit.isSuccess(sent) && sent.value).not.toMatchObject({ context: { sender: {} } });
    const started = ownerLaunch({
      commandId: CommandId.make("c"),
      projectId: project,
      title: "New",
      modelSelection: on("claudeAgent"),
      runtimeMode: "auto-accept-edits",
      interactionMode: "default",
      workspaceStrategy: { type: "root" },
      initialMessage: { text: "Hello", attachments: [], context: forged },
    } as unknown as OrchestrationV2ThreadLaunchInput);
    expect(started.initialMessage).toMatchObject({ context: { version: 1, records: [] } });
    expect(started.initialMessage).not.toMatchObject({ context: { sender: {} } });
  });

  it("does not let the owner reword a guest's waiting message", () => {
    queue = [{ id: "q", ai: on("claudeAgent") }];
    const edit = { type: "queued-run.edit", runId: "q", text: "Other" };
    expect(Exit.isSuccess(asOwner(edit))).toBe(true);
    noteMessage(baseDir, MessageId.make("message-q"), thread, LINK);
    expect(Exit.isFailure(asOwner(edit))).toBe(true);
    expect(Exit.isSuccess(asOwner({ type: "queued-run.cancel", runId: "q" }))).toBe(true);
  });
});

describe("waiting messages", () => {
  beforeEach(() => share("claudeAgent"));
  const wrote = (link: string) => noteMessage(baseDir, MessageId.make("message-q"), thread, link);
  const edit = { type: "queued-run.edit", runId: "q", text: "Other" };

  it("can only be rewritten by whoever wrote them", () => {
    queue = [{ id: "q", ai: on("claudeAgent") }];
    expect(attempt(edit).refused).toMatch(/Only its writer/);
    wrote("other");
    expect(attempt(edit).refused).toMatch(/Only its writer/);
    expect(guestMessages(baseDir).get("message-q")).toMatchObject({ link: "other" });
    wrote(LINK);
    expect(attempt(edit)).toHaveProperty("ran");
  });

  it("cannot be claimed by sending with the ID of someone else's", () => {
    queue = [{ id: "q", ai: on("claudeAgent") }];
    const claim = message({ messageId: MessageId.make("message-q") });
    expect(attempt(claim).refused).toMatch(/Only its writer/);
    expect(guestMessages(baseDir).has("message-q")).toBe(false);
    wrote("other");
    expect(attempt(claim).refused).toMatch(/Only its writer/);
    expect(guestMessages(baseDir).get("message-q")).toMatchObject({ link: "other" });
    // The same request may come again when a connection drops.
    wrote(LINK);
    expect(attempt(claim)).toHaveProperty("ran");
  });

  it("cannot start a thread with the ID of a message that already exists", () => {
    queue = [{ id: "q", ai: on("claudeAgent") }];
    const started = (more: object = {}) => {
      const input = {
        commandId: CommandId.make("c"),
        projectId: project,
        title: "New",
        modelSelection: on("claudeAgent"),
        runtimeMode: "auto-accept-edits",
        interactionMode: "default",
        workspaceStrategy: { type: "root" },
        initialMessage: {
          text: "Hello",
          attachments: [],
          messageId: MessageId.make("message-q"),
        },
        ...more,
      } as unknown as OrchestrationV2ThreadLaunchInput;
      return Effect.runSyncExit(guest().launch(input));
    };
    expect(Exit.isFailure(started())).toBe(true);
    expect(guestMessages(baseDir).has("message-q")).toBe(false);
    expect(Exit.isFailure(started({ threadId: ThreadId.make("fresh") }))).toBe(true);
    expect(guestMessages(baseDir).has("message-q")).toBe(false);
    wrote("other");
    expect(Exit.isFailure(started())).toBe(true);
    expect(guestMessages(baseDir).get("message-q")).toMatchObject({ link: "other" });
  });

  it("cannot claim a message that lives in another thread", () => {
    queue = [{ id: "q", ai: on("claudeAgent") }];
    const elsewhere = ThreadId.make("other");
    open.add(elsewhere);
    const claim = {
      commandId: CommandId.make("c"),
      threadId: elsewhere,
      ...message({ messageId: MessageId.make("message-q"), threadId: elsewhere }),
    };
    expect(attempt(claim).refused).toMatch(/Only its writer/);
    expect(guestMessages(baseDir).has("message-q")).toBe(false);
  });

  it("are checked without reading the shell of every thread", () => {
    const reads = (id: string) => {
      shellReads = 0;
      expect(attempt(message({ messageId: MessageId.make(id) }))).toHaveProperty("ran");
      return shellReads;
    };
    const before = reads("first");
    for (let i = 0; i < 50; i++) open.add(ThreadId.make(`thread-${i}`));
    expect(reads("second")).toBe(before);
  });

  it("are checked by the AI they run on", () => {
    wrote(LINK);
    queue = [{ id: "q", ai: on("codex") }];
    const requests = [
      edit,
      { type: "queued-message.promote-to-steer", queuedRunId: "q", targetRunId: "r" },
      { type: "queued-run.reorder", runId: "q", beforeRunId: null },
    ];
    for (const request of requests) expect(attempt(request).refused).toMatch(NOT_YOURS);
    expect(attempt({ ...edit, modelSelection: on("claudeAgent") })).toHaveProperty("ran");
    expect(attempt({ ...edit, runId: "gone" }).refused).toMatch(/isn't waiting/);
  });

  it("that follow the thread are checked by its AI", () => {
    wrote(LINK);
    queue = [{ id: "q", ai: on("claudeAgent"), follows: true }];
    current.modelSelection = on("codex");
    expect(attempt(edit).refused).toMatch(NOT_YOURS);
    current.modelSelection = on("claudeAgent");
    expect(attempt(edit).ran).toMatchObject({ modelSelection: on("claudeAgent") });
  });

  const cancelled = () =>
    sent.map((command) => command.type === "queued-run.cancel" && command.runId);
  const waitingFrom = (link: string, id: string) => {
    noteMessage(baseDir, MessageId.make(`message-${id}`), thread, link);
    queue.push({ id, ai: on("claudeAgent") });
  };
  const sweep = () => Effect.runSync(Effect.provide(cancelWithdrawn, services()));

  it("of a guest are cancelled when the AI is taken back, and no others", () => {
    queue = [{ id: "owner", ai: on("claudeAgent") }];
    waitingFrom(LINK, "mine");
    waitingFrom("other", "theirs");
    expect(sweep()).toBe(true);
    expect(cancelled()).toEqual([]);
    share("codex");
    sweep();
    expect(cancelled()).toEqual(["mine"]);
    // The daemon removes an unlinked device from the list.
    write(SHARED_AI, {});
    sweep();
    expect(cancelled()).toEqual(["mine", "theirs"]);
  });

  it("of a guest are cancelled when the project is taken back", () => {
    waitingFrom(LINK, "mine");
    write(SHARING, {});
    sweep();
    expect(cancelled()).toEqual(["mine"]);
  });

  it("that already run are stopped, and no one else's", () => {
    queue = [{ id: "owner", ai: on("claudeAgent"), running: true }];
    noteMessage(baseDir, MessageId.make("message-mine"), thread, LINK);
    queue.push({ id: "mine", ai: on("claudeAgent"), running: true });
    sweep();
    expect(sent).toEqual([]);
    // What a pause writes.
    write(SHARED_AI, {});
    write(SHARING, {});
    sweep();
    expect(sent).toMatchObject([{ type: "run.interrupt", runId: "mine" }]);
    // What the owner has waiting goes on.
    expect(sent[0]).not.toHaveProperty("holdQueue");
  });

  it.each(["preparing", "starting", "waiting"] as const)(
    "that are still %s are stopped, and no one else's",
    (status) => {
      queue = [{ id: "owner", ai: on("claudeAgent"), status }];
      noteMessage(baseDir, MessageId.make("message-mine"), thread, LINK);
      queue.push({ id: "mine", ai: on("claudeAgent"), status });
      sweep();
      expect(sent).toEqual([]);
      write(SHARED_AI, {});
      write(SHARING, {});
      sweep();
      expect(sent).toMatchObject([{ type: "run.interrupt", runId: "mine" }]);
    },
  );

  it("are looked at by themselves after a change", async () => {
    const run = Effect.gen(function* () {
      yield* watch;
      yield* Effect.promise(() => new Promise((done) => setTimeout(done, 300)));
      waitingFrom(LINK, "mine");
      share();
      yield* Effect.promise(() => new Promise((done) => setTimeout(done, 1_500)));
    });
    await Effect.runPromise(Effect.scoped(Effect.provide(run, services())));
    expect(cancelled()).toEqual(["mine"]);
  });

  it("remember their guest after a restart", () => {
    attempt(message());
    expect(guestMessages(baseDir).get("hello")).toMatchObject({ thread, link: LINK });
    const saved = JSON.parse(fs.readFileSync(path.join(baseDir, "guest-messages.json"), "utf8"));
    expect(saved.hello).toMatchObject({ thread, link: LINK });
  });
});

describe("naming a thread", () => {
  const chat = { id: thread, modelSelection: on("claudeAgent") };

  it("uses the owner's choice in the owner's threads", () => {
    expect(namingAi(baseDir, chat, on("codex"))).toEqual(on("codex"));
  });

  it("uses only what is shared in a guest's", () => {
    noteMessage(baseDir, MessageId.make("hello"), thread, LINK);
    share("claudeAgent", "codex");
    expect(namingAi(baseDir, chat, on("codex"))).toEqual(on("codex"));
    share("claudeAgent");
    expect(namingAi(baseDir, chat, on("codex"))).toEqual(on("claudeAgent"));
    share();
    expect(namingAi(baseDir, chat, on("codex"))).toBeNull();
  });
});

describe("what a guest learns about the server", () => {
  const provider = (instanceId: string, enabled = true) =>
    ({
      instanceId,
      driver: drivers[instanceId],
      enabled,
      auth: { status: "authenticated", label: "owner@example.com" },
      models: [],
    }) as unknown as ServerProvider;
  const all = [
    provider("claudeAgent"),
    provider("claude_work"),
    provider("codex"),
    provider("cursor"),
  ];
  const listed = (event: ServerConfigStreamEvent | undefined) => {
    const providers =
      event?.type === "snapshot"
        ? event.config.providers
        : event?.type === "providerStatuses"
          ? event.payload.providers
          : [];
    return providers.map(({ instanceId }) => instanceId as string);
  };

  it("lists the agents it may run, as the list is at each event", async () => {
    const as = guest();
    const config = { environment: { capabilities: {} }, providers: all } as unknown as Config;
    const statuses = { version: 1, type: "providerStatuses", payload: { providers: all } } as const;
    const events: ServerConfigStreamEvent[] = [
      { version: 1, type: "snapshot", config },
      statuses,
      statuses,
    ];
    const lists = [["codex", "cursor"], ["claude_work"], []];
    const seen = await Effect.runPromise(
      Stream.fromIterable(events).pipe(
        Stream.rechunk(1),
        Stream.tap(() => Effect.sync(() => share(...(lists.shift() ?? [])))),
        (stream) => guestConfigEvents(stream, as),
        Stream.map(listed),
        Stream.runCollect,
      ),
    );
    expect([...seen]).toEqual([["codex"], ["claude_work"], []]);
  });
});

it("knows a guest's link by the subject of its session", () => {
  expect(guestLink(`hyperlattice-guest:${LINK}`)).toBe(LINK);
  expect(guestLink(`hyperlattice-device:${LINK}`)).toBeNull();
  expect(guestLink("one-time-token")).toBeNull();
  // An empty or odd link has no list.
  for (const link of ["", "__proto__", "constructor"]) {
    share("claudeAgent");
    expect(guest(link).ai().size).toBe(0);
  }
});
